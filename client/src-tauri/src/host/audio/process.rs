//! 当排除列表非空时，只采集可辨识且未被排除的应用进程树。
use std::collections::{BTreeMap, HashMap, HashSet};
use std::mem::ManuallyDrop;
use std::path::Path;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use windows::Win32::Foundation::{CloseHandle, ERROR_NO_MORE_FILES, HANDLE};
use windows::Win32::Media::Audio::*;
use windows::Win32::System::Com::StructuredStorage::{
    PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0,
};
use windows::Win32::System::Com::{
    BLOB, CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, IAgileObject,
    IAgileObject_Impl,
};
use windows::Win32::System::Diagnostics::ToolHelp::*;
use windows::Win32::System::Threading::{
    CreateEventW, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    WaitForSingleObject,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows::Win32::UI::Controls::Dialogs::*;
use windows::core::{HRESULT, Interface, PWSTR, implement, w};

use super::{CaptureStream, Converter, Format, device_id};
use airhand_proto::media::AUDIO_SAMPLE_RATE;

const DISCOVERY: Duration = Duration::from_millis(100);
// Hold samples through the next process scan so a newly excluded child can invalidate them.
const MIX_DELAY: Duration = Duration::from_millis(125);
const FRAME: usize = AUDIO_SAMPLE_RATE as usize / 100;
const SAMPLES: usize = FRAME * 2;
// OBS 的进程环回从 Windows 10 2004 开启，早于微软示例列出的 20348。
const MIN_PROCESS_LOOPBACK_BUILD: u32 = 19041;

pub(crate) fn supports_exclusions() -> bool {
    windows_version::OsVersion::current().build >= MIN_PROCESS_LOOPBACK_BUILD
}

pub(crate) fn pick_executables() -> Result<Vec<String>> {
    let mut paths = vec![0u16; 32_768];
    let mut dialog = OPENFILENAMEW {
        lStructSize: size_of::<OPENFILENAMEW>() as u32,
        lpstrFilter: w!("Applications (*.exe)\0*.exe\0\0"),
        lpstrFile: PWSTR(paths.as_mut_ptr()),
        nMaxFile: paths.len() as u32,
        Flags: OFN_EXPLORER | OFN_ALLOWMULTISELECT | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    if !unsafe { GetOpenFileNameW(&mut dialog) }.as_bool() {
        let error = unsafe { CommDlgExtendedError() };
        ensure!(error.0 == 0, "Windows file picker failed (0x{:x})", error.0);
        return Ok(Vec::new());
    }
    let mut parts = paths
        .split(|&ch| ch == 0)
        .take_while(|part| !part.is_empty());
    let first = parts.next().context("missing file selection")?;
    // 选多个时首项是目录，其余项是文件名。用可执行文件名，应用升级改变目录后仍可匹配。
    let names: Vec<_> = parts.map(String::from_utf16_lossy).collect();
    if !names.is_empty() {
        return Ok(names);
    }
    let path = String::from_utf16_lossy(first);
    Ok(Path::new(&path)
        .file_name()
        .and_then(|n| n.to_str())
        .map(str::to_owned)
        .into_iter()
        .collect())
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

struct Process {
    parent: u32,
    image: String,
}

fn processes() -> Result<HashMap<u32, Process>> {
    unsafe {
        let snapshot = Handle(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)?);
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        Process32FirstW(snapshot.0, &mut entry)?;
        let mut processes = HashMap::new();
        loop {
            let end = entry
                .szExeFile
                .iter()
                .position(|&c| c == 0)
                .unwrap_or(entry.szExeFile.len());
            processes.insert(
                entry.th32ProcessID,
                Process {
                    parent: entry.th32ParentProcessID,
                    image: String::from_utf16_lossy(&entry.szExeFile[..end]).to_lowercase(),
                },
            );
            match Process32NextW(snapshot.0, &mut entry) {
                Ok(()) => {}
                Err(e) if e.code() == HRESULT::from_win32(ERROR_NO_MORE_FILES.0) => break,
                Err(e) => return Err(e.into()),
            }
        }
        Ok(processes)
    }
}

fn lineage(processes: &HashMap<u32, Process>, mut pid: u32) -> impl Iterator<Item = u32> + '_ {
    let mut visited = HashSet::new();
    std::iter::from_fn(move || {
        if pid == 0 || !visited.insert(pid) {
            return None;
        }
        let process = processes.get(&pid)?;
        let current = pid;
        pid = process.parent;
        Some(current)
    })
}

fn allowed_roots(
    processes: &HashMap<u32, Process>,
    active: &HashSet<u32>,
    exclusions: &HashSet<String>,
) -> HashSet<u32> {
    let excluded: HashSet<_> = processes
        .iter()
        .filter(|(_, p)| exclusions.contains(&p.image))
        .map(|(&pid, _)| pid)
        .collect();
    // 进程环回含子进程。排除项的祖先也不能作为采集根，否则会把排除项一起采进来。
    let ancestors: HashSet<u32> = excluded
        .iter()
        .flat_map(|&pid| lineage(processes, pid))
        .collect();
    let allowed: HashSet<_> = active
        .iter()
        .copied()
        .filter(|pid| {
            processes
                .get(pid)
                .is_some_and(|process| !process.image.is_empty())
        })
        .filter(|pid| {
            !ancestors.contains(pid) && !lineage(processes, *pid).any(|p| excluded.contains(&p))
        })
        .collect();
    allowed
        .iter()
        .copied()
        .filter(|pid| {
            !lineage(processes, *pid)
                .skip(1)
                .any(|p| allowed.contains(&p))
        })
        .collect()
}

#[implement(IActivateAudioInterfaceCompletionHandler, IAgileObject)]
struct Activated(mpsc::SyncSender<()>);

impl IAgileObject_Impl for Activated_Impl {}

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(
        &self,
        _: windows::core::Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows::core::Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}

struct Source {
    stream: CaptureStream,
    process: Handle,
    _ready: Handle,
}

impl Source {
    fn open(pid: u32) -> Result<Self> {
        unsafe {
            let process = Handle(OpenProcess(
                PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE,
                false,
                pid,
            )?);
            let (ready, done) = mpsc::sync_channel(1);
            let callback: IActivateAudioInterfaceCompletionHandler = Activated(ready).into();
            let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
                ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
                Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
                    ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                        TargetProcessId: pid,
                        ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
                    },
                },
            };
            // PROPVARIANT 的 Drop 会释放 VT_BLOB 的缓冲区。这里的缓冲区借用栈上的 params。
            let blob = ManuallyDrop::new(PROPVARIANT {
                Anonymous: PROPVARIANT_0 {
                    Anonymous: ManuallyDrop::new(PROPVARIANT_0_0 {
                        vt: VT_BLOB,
                        Anonymous: PROPVARIANT_0_0_0 {
                            blob: BLOB {
                                cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
                                pBlobData: (&raw mut params).cast(),
                            },
                        },
                        ..Default::default()
                    }),
                },
            });
            let operation = ActivateAudioInterfaceAsync(
                VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
                &IAudioClient::IID,
                Some(&*blob),
                &callback,
            )?;
            done.recv_timeout(Duration::from_secs(2))
                .context("activating application audio capture")?;
            let mut status = HRESULT(0);
            let mut interface = None;
            operation.GetActivateResult(&mut status, &mut interface)?;
            status.ok()?;
            let client: IAudioClient = interface
                .context("application audio client missing")?
                .cast()?;
            let format = super::float_stereo(AUDIO_SAMPLE_RATE);
            let format = (&raw const format).cast::<WAVEFORMATEX>();
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK
                    | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                    | AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                0,
                0,
                format,
                None,
            )?;
            let ready = Handle(CreateEventW(None, false, false, None)?);
            client.SetEventHandle(ready.0)?;
            let capture = client.GetService()?;
            client.Start()?;
            let conv = Converter::new(Format::native());
            Ok(Self {
                stream: CaptureStream {
                    client,
                    capture,
                    conv,
                    process: true,
                    _com: super::Com::init()?,
                },
                process,
                _ready: ready,
            })
        }
    }

    fn alive(&self) -> bool {
        unsafe {
            WaitForSingleObject(self.process.0, 0) == windows::Win32::Foundation::WAIT_TIMEOUT
        }
    }
}

pub(in crate::host::audio) struct Filtered {
    enumerator: IMMDeviceEnumerator,
    device: String,
    sessions: IAudioSessionManager2,
    excluded: HashSet<String>,
    sources: HashMap<u32, Source>,
    next_scan: Instant,
    mixer: Mixer,
    scratch: Vec<f32>,
}

impl Filtered {
    pub fn open(exclusions: &[String]) -> Result<Self> {
        ensure!(
            supports_exclusions(),
            "application audio exclusions require Windows build {MIN_PROCESS_LOOPBACK_BUILD} or newer"
        );
        let (enumerator, device, sessions) = unsafe {
            // Loopback::open 也可能已初始化过该线程。
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let sessions: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
            (enumerator, device_id(&device)?, sessions)
        };
        Ok(Self {
            enumerator,
            device,
            sessions,
            excluded: exclusions.iter().map(|name| name.to_lowercase()).collect(),
            sources: HashMap::new(),
            next_scan: Instant::now(),
            mixer: Mixer::new(),
            scratch: Vec::new(),
        })
    }

    fn refresh(&mut self) -> Result<()> {
        let mut active = HashSet::new();
        unsafe {
            let sessions = self.sessions.GetSessionEnumerator()?;
            for i in 0..sessions.GetCount()? {
                let session = sessions.GetSession(i)?;
                if session.GetState()? != AudioSessionStateActive {
                    continue;
                }
                let session: IAudioSessionControl2 = session.cast()?;
                let mut pid = 0;
                // AUDCLNT_S_NO_SINGLE_PROCESS 也会返回 PID，但该 PID 无法代表整条会话。
                let status = (Interface::vtable(&session).GetProcessId)(
                    Interface::as_raw(&session),
                    &mut pid,
                );
                status.ok()?;
                if status.0 == 0 && pid != 0 {
                    active.insert(pid);
                }
            }
        }
        let processes = processes()?;
        let roots = allowed_roots(&processes, &active, &self.excluded);
        let count = self.sources.len();
        self.sources
            .retain(|pid, source| roots.contains(pid) && source.alive());
        if count != self.sources.len() {
            self.mixer.clear();
        }
        for pid in roots {
            if let std::collections::hash_map::Entry::Vacant(entry) = self.sources.entry(pid) {
                match Source::open(pid) {
                    Ok(source) => {
                        entry.insert(source);
                    }
                    Err(e)
                        if e.downcast_ref::<windows::core::Error>()
                            .is_some_and(|e| e.code() == HRESULT::from_win32(87)) =>
                    {
                        // The process exited between the session snapshot and activation.
                        tracing::debug!(pid, "{e:#}");
                    }
                    Err(e) => {
                        return Err(e.context(format!("opening application audio for PID {pid}")));
                    }
                }
            }
        }
        Ok(())
    }

    pub fn default_changed(&self) -> bool {
        unsafe { self.enumerator.GetDefaultAudioEndpoint(eRender, eConsole) }
            .map_or(true, |d| device_id(&d).map_or(true, |id| id != self.device))
    }

    pub fn read(&mut self, out: &mut Vec<f32>) -> Result<Option<Instant>> {
        let now = Instant::now();
        if now >= self.next_scan {
            if now.saturating_duration_since(self.next_scan) >= MIX_DELAY {
                self.mixer.clear();
                for source in self.sources.values_mut() {
                    self.scratch.clear();
                    source.stream.read(&mut self.scratch)?;
                }
            }
            self.refresh()?;
            self.next_scan = Instant::now() + DISCOVERY;
        }
        for source in self.sources.values_mut() {
            loop {
                self.scratch.clear();
                match source.stream.read_packet(&mut self.scratch)? {
                    Some(Some(at)) => self.mixer.push(at, &self.scratch),
                    Some(None) => continue,
                    None => break,
                }
            }
        }
        Ok(self.mixer.read(now, out))
    }
}

/// 按各路 WASAPI 的 QPC 时间戳对齐，跨次读取补齐同一时间段的其他来源。
struct Mixer {
    origin: Instant,
    blocks: BTreeMap<usize, Box<[f32; SAMPLES]>>,
    next: usize,
}

impl Mixer {
    fn new() -> Self {
        Self {
            origin: Instant::now(),
            blocks: BTreeMap::new(),
            next: 0,
        }
    }

    fn clear(&mut self) {
        self.blocks.clear();
    }

    fn push(&mut self, at: Instant, pcm: &[f32]) {
        let mut frame = ((at.saturating_duration_since(self.origin).as_secs_f64()
            * AUDIO_SAMPLE_RATE as f64)
            .round()) as usize;
        for pair in pcm.chunks_exact(2) {
            let block = frame / FRAME;
            if block >= self.next {
                let index = frame % FRAME * 2;
                let mix = self
                    .blocks
                    .entry(block)
                    .or_insert_with(|| Box::new([0.0; SAMPLES]));
                mix[index] += pair[0];
                mix[index + 1] += pair[1];
            }
            frame += 1;
        }
    }

    fn read(&mut self, now: Instant, out: &mut Vec<f32>) -> Option<Instant> {
        let due = now
            .saturating_duration_since(self.origin)
            .saturating_sub(MIX_DELAY)
            .as_millis() as usize
            / 10;
        let (&first, _) = self.blocks.first_key_value()?;
        if first >= due {
            return None;
        }
        let base = out.len();
        while let Some((&block, _)) = self.blocks.first_key_value() {
            if block >= due || block - first > 20 {
                break;
            }
            let offset = base + (block - first) * SAMPLES;
            out.resize(offset, 0.0);
            let (_, samples) = self.blocks.pop_first().expect("the first block exists");
            out.extend(samples.iter().map(|v| v.clamp(-1.0, 1.0)));
            self.next = block + 1;
        }
        Some(self.origin + Duration::from_millis(first as u64 * 10))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn excludes_multiple_apps_and_their_children_without_double_capture() {
        let processes: HashMap<_, _> = [
            (1, 0, "launcher.exe"),
            (2, 1, "oopz.exe"),
            (3, 2, "helper.exe"),
            (4, 1, "chat.exe"),
            (5, 1, "game.exe"),
            (6, 5, "game-helper.exe"),
            (7, 4, "worker.exe"),
        ]
        .into_iter()
        .map(|(pid, parent, image)| {
            (
                pid,
                Process {
                    parent,
                    image: image.to_string(),
                },
            )
        })
        .collect();
        let active = (1..=7).collect();
        let excluded = ["oopz.exe".to_string(), "chat.exe".to_string()].into();
        assert_eq!(allowed_roots(&processes, &active, &excluded), [5].into());
    }

    #[test]
    fn combines_only_overlapping_samples_and_starts_at_the_first_block() {
        let mut mix = Mixer::new();
        let start = mix.origin + Duration::from_millis(30);
        mix.push(start, &[0.2; SAMPLES * 2]);
        mix.push(start + Duration::from_millis(10), &[0.3; SAMPLES]);
        let mut out = Vec::new();
        assert_eq!(mix.read(start, &mut out), None);
        assert_eq!(
            mix.read(start + Duration::from_secs(1), &mut out),
            Some(start)
        );
        assert_eq!(&out[..SAMPLES], &[0.2; SAMPLES]);
        assert_eq!(&out[SAMPLES..], &[0.5; SAMPLES]);
    }
}

#[cfg(test)]
mod live_tests {
    use super::*;

    // 启动三个不同名称的独立进程，用不可混淆的测试音验证音频会话发现、系统采集和混音。
    #[test]
    #[ignore = "requires Windows 10 version 2004 or newer and an output device"]
    fn configured_apps_are_excluded_from_live_audio() {
        use std::process::{Child, Command, Stdio};

        struct Playing(Child);
        impl Drop for Playing {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        let scratch = tempfile::tempdir().unwrap();
        let exe = std::env::current_exe().unwrap();
        let names = [
            "airhand-test-voice.exe",
            "airhand-test-chat.exe",
            "airhand-test-game.exe",
        ];
        let start = |index: usize| {
            let path = scratch.path().join(names[index]);
            if !path.exists() {
                std::fs::copy(&exe, &path).unwrap();
            }
            Playing(
                Command::new(path)
                    .args(["live_audio_player", "--ignored", "--nocapture"])
                    .env("AIRHAND_TEST_TONE_HZ", [440, 880, 660][index].to_string())
                    .stdin(Stdio::null())
                    .spawn()
                    .unwrap(),
            )
        };
        let mut voice = start(0);
        let _chat = start(1);
        let game = start(2);
        std::thread::sleep(Duration::from_secs(1));
        crate::host::clock::init();
        let mut cap =
            Filtered::open(&names[..2].iter().map(|s| s.to_string()).collect::<Vec<_>>()).unwrap();
        let mut record = || {
            let mut pcm = Vec::new();
            let until = Instant::now() + Duration::from_secs(2);
            while Instant::now() < until {
                cap.read(&mut pcm).unwrap();
                std::thread::sleep(Duration::from_millis(5));
            }
            pcm
        };
        let powers = |pcm: &[f32]| {
            // 50 ms contains an integer number of cycles of all three tones. Sum the
            // powers per window so a gap in captured packets can't cancel a tone.
            let window = AUDIO_SAMPLE_RATE as usize / 20 * 2;
            let tone = |freq: f64| {
                pcm.chunks_exact(window)
                    .map(|samples| {
                        let (re, im) = samples.iter().step_by(2).enumerate().fold(
                            (0.0, 0.0),
                            |(re, im), (i, &x)| {
                                let phase = i as f64 * freq * std::f64::consts::TAU
                                    / AUDIO_SAMPLE_RATE as f64;
                                (
                                    re + phase.cos() * f64::from(x),
                                    im + phase.sin() * f64::from(x),
                                )
                            },
                        );
                        re * re + im * im
                    })
                    .sum::<f64>()
            };
            let (game, voice, chat) = (tone(660.0), tone(440.0), tone(880.0));
            println!("tone powers: game={game:.6} voice={voice:.6} chat={chat:.6}");
            (game, voice, chat)
        };
        let check = |pcm: Vec<f32>| {
            let (game, voice, chat) = powers(&pcm);
            assert!(game > 0.1 && game > voice * 100.0 && game > chat * 100.0);
            game
        };
        let mut system = super::super::Loopback::open().unwrap();
        let mut baseline = Vec::new();
        let until = Instant::now() + Duration::from_millis(500);
        while Instant::now() < until {
            system.read(&mut baseline).unwrap();
            std::thread::sleep(Duration::from_millis(5));
        }
        let (_, voice_power, chat_power) = powers(&baseline);
        assert!(voice_power > 0.1 && chat_power > 0.1);
        drop(system);
        check(record());
        let _ = voice.0.kill();
        let _ = voice.0.wait();
        let _voice_after_restart = start(0);
        let game_power = check(record());
        drop(game);
        std::thread::sleep(DISCOVERY + MIX_DELAY);
        let (game, voice, chat) = powers(&record());
        assert!(game + voice + chat < game_power / 100.0);
    }

    #[test]
    #[ignore = "child process for the live capture test"]
    fn live_audio_player() {
        let freq: f64 = std::env::var("AIRHAND_TEST_TONE_HZ")
            .unwrap()
            .parse()
            .unwrap();
        let _player = super::super::TonePlayer::start(freq, 0.008).unwrap();
        std::thread::sleep(Duration::from_secs(15));
    }
}
