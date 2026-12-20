use airhand_proto::session::{Annotation, ControllerMsg, HostMsg, OverlayAnnotation};
use airhand_proto::{SessionLane, framing};

#[test]
fn old_annotation_capability_defaults_to_basic_tools() {
    let old = [0x82, 0x18, 0x1b, 0x81, 0x07];
    assert!(matches!(
        framing::decode_known::<HostMsg>(&old).unwrap(),
        HostMsg::Annotation {
            generation: 7,
            overlay: false
        }
    ));
    let wire = framing::to_vec(&HostMsg::Annotation {
        generation: 9,
        overlay: true,
    });
    assert!(matches!(
        framing::decode_known::<HostMsg>(&wire).unwrap(),
        HostMsg::Annotation {
            generation: 9,
            overlay: true
        }
    ));
}

#[test]
fn overlay_images_use_bulk_but_transforms_and_clears_remain_control() {
    for data in [None, Some("AAAA".into())] {
        let bulk = data.is_some();
        let action = Annotation::Overlay {
            op: OverlayAnnotation::Image {
                display: "main".into(),
                id: 1,
                data,
                at: [5000, 5000],
                size: [1000, 2000],
                rotation: 0,
            },
        };
        assert!(action.valid());
        let msg = ControllerMsg::Annotate {
            generation: 3,
            action,
        };
        assert_eq!(
            msg.lane(),
            if bulk {
                SessionLane::Bulk
            } else {
                SessionLane::Control
            }
        );
        let wire = framing::to_vec(&msg);
        let decoded: ControllerMsg = framing::decode_known(&wire).unwrap();
        assert_eq!(framing::to_vec(&decoded), wire);
    }
    let action = Annotation::Overlay {
        op: OverlayAnnotation::Clear { through: 7 },
    };
    assert!(action.valid());
    assert_eq!(
        ControllerMsg::Annotate {
            generation: 3,
            action
        }
        .lane(),
        SessionLane::Control
    );
}

#[test]
fn overlay_validates_coordinates_colors_and_text() {
    let pen = |point, color| OverlayAnnotation::Pen {
        display: "main".into(),
        id: 1,
        points: vec![point],
        color: Some(color),
    };
    assert!(pen([0, 10000], 0xffffff).valid());
    assert!(!pen([0, 10001], 0xffffff).valid());
    assert!(!pen([0, 10000], 0x1000000).valid());
    let text = |value: &str| OverlayAnnotation::Text {
        color: None,
        display: "main".into(),
        id: 1,
        at: [0, 0],
        text: value.into(),
    };
    assert!(text(&"😀".repeat(100)).valid());
    assert!(!text(&"😀".repeat(101)).valid());
    assert!(!text("bad\ntext").valid());
}

#[test]
fn independent_input_permissions_roundtrip_and_keep_release_all() {
    use airhand_proto::session::{HostMsg, InputEvent, InputPermissions};
    let permissions = InputPermissions {
        mouse: false,
        keyboard: true,
    };
    let bytes = minicbor::to_vec(HostMsg::InputPermissions(permissions)).unwrap();
    assert!(
        matches!(minicbor::decode::<HostMsg>(&bytes).unwrap(), HostMsg::InputPermissions(p) if p == permissions)
    );
    assert!(!permissions.allows(&InputEvent::MouseDelta { dx: 1, dy: 2 }));
    assert!(permissions.allows(&InputEvent::Text {
        text: "text".into()
    }));
    assert!(permissions.allows(&InputEvent::ReleaseAll));
}

#[test]
fn text_colors_roundtrip_and_old_text_defaults_to_yellow() {
    for color in [None, Some(0), Some(0x123456), Some(0xffffff)] {
        let op = OverlayAnnotation::Text {
            display: "main".into(),
            id: 1,
            at: [2000, 3000],
            text: "hello".into(),
            color,
        };
        assert!(op.valid());
        let wire = framing::to_vec(&op);
        let decoded: OverlayAnnotation = framing::decode_known(&wire).unwrap();
        assert_eq!(decoded, op);
    }
    let old: OverlayAnnotation = serde_json::from_str(
        r#"{"type":"text","display":"main","id":1,"at":[2000,3000],"text":"old"}"#,
    )
    .unwrap();
    assert!(matches!(old, OverlayAnnotation::Text { color: None, .. }));
    let invalid = OverlayAnnotation::Text {
        display: "main".into(),
        id: 1,
        at: [0, 0],
        text: "hello".into(),
        color: Some(0x1000000),
    };
    assert!(!invalid.valid());
}
