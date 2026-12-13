//! 被控端的端到端身份和授权（协议见 `airhand_proto::handshake`）：本机的身份密钥、配对码、配对过的控制端。
//!
//! * 都保存在 config.toml 里（`[host]`、`[[paired]]`，见 [`crate::config`]），身份密钥和配对码加密保存；
//! * 配对的规则（没配对过的都要配对码、连错几次暂停、换码之后旧握手作废）和 Android 共用，在
//!   [`airhand_link::host::pairing`]；这里只管保存到哪里、托盘里显示什么；
//! * 更换控制码时配对码也换一个、配对过的控制端全部忘掉（见 [`DesktopGate::reset`]）。

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use airhand_proto::session::InputPermissions;
use tokio::sync::watch;

use airhand_link::host::{Admitted, Gate, Pairing, PairingState, PairingStore};
use airhand_link::secure::{Identity, PairingAttempt, hex};
use airhand_proto::handshake::PublicKey;
use tracing::{info, warn};

use crate::config;
use crate::status::StatusHub;

pub struct DesktopGate {
    identity: Identity,
    pairing: Pairing,
    hub: StatusHub,
    policy: watch::Sender<Policies>,
    policy_updates: Mutex<()>,
}

pub(super) struct Policies {
    inputs: HashMap<PublicKey, InputPermissions>,
    pub annotations_disabled: bool,
}

impl Policies {
    pub fn input(&self, key: &PublicKey) -> InputPermissions {
        self.inputs.get(key).copied().unwrap_or_default()
    }
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InputSetting {
    Mouse,
    Keyboard,
    ViewOnly,
}

/// 配对状态写进 config.toml，托盘里显示配对码、暂停了没有、配对过几个
struct ConfigStore(StatusHub);

impl PairingStore for ConfigStore {
    fn changed(&self, state: &PairingState) {
        if let Err(e) = config::save_pairing_state(state) {
            warn!("can't save the pairing state: {e:#}");
        }
        publish(&self.0, state);
    }
}

fn publish(hub: &StatusHub, state: &PairingState) {
    let pairing = Some(state.code.clone());
    let (locked, paired) = (state.locked, state.paired.len());
    hub.send_if_modified(|s| {
        let changed =
            s.host.pairing != pairing || s.host.pairing_locked != locked || s.host.paired != paired;
        s.host.pairing = pairing;
        s.host.pairing_locked = locked;
        s.host.paired = paired;
        changed
    });
}

impl DesktopGate {
    /// 读出 config.toml 里的身份、配对码、配对过的控制端；没有的生成并保存（写不进去的只在这次运行里有效）
    pub fn load(hub: StatusHub) -> Arc<Self> {
        let saved = config::host_security();
        let identity = match saved.key {
            Some(k) => Identity::from_private(k),
            None => {
                let id = Identity::generate();
                if let Err(e) = config::save_host_key(id.private()) {
                    warn!(
                        "can't save this computer's identity ({e:#}); controllers will see a new one after a restart"
                    );
                }
                info!(key = %hex(id.public()), "created this computer's end-to-end identity");
                id
            }
        };
        let pairing = Pairing::new(Some(saved.pairing), ConfigStore(hub.clone()));
        let state = pairing.state();
        info!(key = %hex(identity.public()), paired = state.paired.len(), "host identity loaded");
        publish(&hub, &state);
        let annotations_disabled = config::settings().annotations_disabled;
        if cfg!(windows) {
            hub.send_modify(|s| s.host.annotations_disabled = Some(annotations_disabled));
        }
        Arc::new(Self {
            identity,
            pairing,
            hub,
            policy: watch::Sender::new(Policies {
                inputs: HashMap::new(),
                annotations_disabled,
            }),
            policy_updates: Mutex::new(()),
        })
    }

    /// 本机用户换一个配对码（托盘菜单）：暂停的配对也随之恢复。配对过的控制端不受影响
    pub fn new_pairing_code(&self) {
        self.pairing.new_code();
    }

    /// 忘掉所有配对过的控制端（托盘菜单）：它们下次要重新输入配对码
    pub fn forget_paired(&self) {
        self.pairing.forget();
    }

    /// 更换控制码：配对码也换一个，配对过的控制端全部忘掉
    pub fn reset(&self) {
        self.pairing.reset();
    }

    pub(super) fn policies(&self) -> watch::Receiver<Policies> {
        self.policy.subscribe()
    }

    pub fn set_input(&self, session_id: u64, setting: InputSetting, on: bool) {
        let _update = self.policy_updates.lock().unwrap();
        let Some(key) = self
            .hub
            .borrow()
            .host
            .controllers
            .iter()
            .find(|c| c.session_id == session_id)
            .map(|c| c.key)
        else {
            return;
        };
        let mut input = self.policy.borrow().input(&key);
        match setting {
            InputSetting::Mouse => input.mouse = on,
            InputSetting::Keyboard => input.keyboard = on,
            InputSetting::ViewOnly => {
                input = InputPermissions {
                    mouse: !on,
                    keyboard: !on,
                }
            }
        }
        self.policy.send_modify(|p| {
            if input == InputPermissions::default() {
                p.inputs.remove(&key);
            } else {
                p.inputs.insert(key, input);
            }
        });
        self.hub.send_modify(|s| {
            for c in s.host.controllers.iter_mut().filter(|c| c.key == key) {
                c.input = Some(input);
            }
        });
    }

    #[cfg(windows)]
    pub fn set_annotations_disabled(&self, disabled: bool) {
        let _update = self.policy_updates.lock().unwrap();
        match config::save_annotations_disabled(disabled) {
            Ok(()) => {
                self.policy
                    .send_modify(|p| p.annotations_disabled = disabled);
                self.hub
                    .send_modify(|s| s.host.annotations_disabled = Some(disabled));
            }
            Err(e) => warn!("can't save annotation settings: {e:#}"),
        }
    }

    /// 会话已经通过认证并开始：只显示加密握手中确认过的名称。服务器的 Incoming 不发布到列表。
    pub fn admitted(&self, session_id: u64, ip: std::net::IpAddr, a: &Admitted) {
        let _update = self.policy_updates.lock().unwrap();
        let input = self.policy.borrow().input(&a.key);
        self.hub.send_modify(|s| {
            s.host.controllers.push(crate::status::Controller {
                session_id,
                peer: airhand_proto::signal::Peer {
                    name: a.name.clone(),
                    ip,
                },
                safety: Some(a.safety.clone()),
                terminal: a.mode == airhand_proto::handshake::SessionMode::Terminal,
                application: a.mode == airhand_proto::handshake::SessionMode::Application,
                extension: matches!(a.mode, airhand_proto::handshake::SessionMode::Extension(_)),
                view_only: a.mode == airhand_proto::handshake::SessionMode::ViewOnly
                    || a.view_only,
                input: Some(input),
                key: a.key,
            });
        });
    }
}

impl Gate for DesktopGate {
    fn identity(&self) -> Identity {
        self.identity.clone()
    }

    fn begin_pairing(&self) -> Option<Box<dyn PairingAttempt + '_>> {
        self.pairing.begin()
    }

    fn is_known(&self, key: &PublicKey) -> bool {
        self.pairing.is_known(key)
    }

    /// 远程终端：本机用户没关掉就提供（见 `host::terminal`）
    fn terminal(&self) -> bool {
        super::terminal::allowed()
    }

    fn extension(&self) -> bool {
        super::virtual_display::available()
    }

    #[cfg(windows)]
    fn application(&self) -> bool {
        super::capture::window::supported()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use airhand_link::host::pairing::MAX_FAILURES;

    /// 名额被占满时，真的握手也被拒绝，控制端不会出现在托盘的列表里；名额放掉之后暂停配对，托盘里看得到
    #[tokio::test]
    async fn reserved_pairing_budget_rejects_a_real_handshake_without_publishing_a_controller() {
        use airhand_link::secure::{
            InitiatorParams, ResponderParams, controller_intro, initiate, respond,
        };
        let hub = crate::status::new_hub();
        let gate = DesktopGate::load(hub.clone());
        let reserved: Vec<_> = (0..MAX_FAILURES)
            .map(|_| gate.begin_pairing().unwrap())
            .collect();
        let code = reserved[0].code().to_string();
        assert_eq!(hub.borrow().host.pairing.as_deref(), Some(code.as_str()));
        let me = Identity::generate();
        let intro = controller_intro(
            "unverified",
            "test",
            Default::default(),
            false,
            Vec::new(),
            false,
        );
        let (a, b) = tokio::io::duplex(65536);
        let (mut ar, mut aw) = tokio::io::split(a);
        let (br, mut bw) = tokio::io::split(b);
        let (initiator, init) = initiate(InitiatorParams {
            code: 123456,
            me: &me,
            host_key: None,
            pairing: Some(&code),
            intro: &intro,
        })
        .unwrap();
        let (controller, host) = tokio::join!(
            initiator.finish(&mut ar, &mut aw),
            respond(
                &init,
                &mut bw,
                async { Ok(br) },
                ResponderParams {
                    code: 123456,
                    gate: &*gate
                }
            ),
        );
        let error = controller
            .err()
            .expect("a sixth concurrent attempt must be refused");
        assert_eq!(
            error.downcast_ref::<airhand_link::Problem>(),
            Some(&airhand_link::Problem::PairingUnavailable)
        );
        assert!(host.is_err());
        assert!(hub.borrow().host.controllers.is_empty());
        drop(reserved);
        assert!(hub.borrow().host.pairing_locked);
        gate.new_pairing_code();
        assert!(!hub.borrow().host.pairing_locked);
        assert_ne!(hub.borrow().host.pairing.as_deref(), Some(code.as_str()));
    }

    #[test]
    fn input_permissions_follow_the_controller_identity_across_sessions() {
        let hub = crate::status::new_hub();
        let gate = DesktopGate::load(hub.clone());
        let mut controller = Admitted {
            key: *Identity::generate().public(),
            name: "controller".into(),
            os: "test".into(),
            safety: String::new(),
            admission: airhand_link::secure::Admission::Known,
            settings: Default::default(),
            audio: false,
            view: Vec::new(),
            privacy: false,
            mode: airhand_proto::handshake::SessionMode::Desktop,
            view_only: false,
        };
        let ip = std::net::Ipv4Addr::LOCALHOST.into();
        gate.admitted(10, ip, &controller);
        gate.set_input(10, InputSetting::Mouse, false);
        hub.send_modify(|status| status.host.controllers.clear());
        gate.admitted(11, ip, &controller);
        controller.key = *Identity::generate().public();
        gate.admitted(12, ip, &controller);
        let status = hub.borrow();
        assert_eq!(
            status.host.controllers[0].input,
            Some(InputPermissions {
                mouse: false,
                keyboard: true
            }),
        );
        assert_eq!(
            status.host.controllers[1].input,
            Some(InputPermissions::default())
        );
    }

    /// 托盘里的配对过几个跟着变；更换控制码时全部忘掉
    #[test]
    fn the_tray_follows_the_pairing_state() {
        let hub = crate::status::new_hub();
        let gate = DesktopGate::load(hub.clone());
        let key = *Identity::generate().public();
        assert!(gate.begin_pairing().unwrap().complete(key, "PC"));
        assert!(gate.is_known(&key));
        assert_eq!(hub.borrow().host.paired, 1);
        gate.reset();
        assert!(!gate.is_known(&key));
        assert_eq!(hub.borrow().host.paired, 0);
    }
}
