//! Exact shared bytes for the imported host/gateway/browser extensions.
use bpane_protocol::{ControlMessage, TileMessage};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Fixtures {
    visibility_shown: String,
    visibility_hidden: String,
    gpu_begin: String,
    gpu_ack: String,
    gpu_reject: String,
    tile_group: String,
}

fn bytes(hex: &str) -> Vec<u8> {
    hex.as_bytes()
        .chunks_exact(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).unwrap(), 16).unwrap())
        .collect()
}

#[test]
fn shared_browser_extensions_match_native_encoders_and_decoders() {
    let fixtures: Fixtures =
        serde_json::from_str(include_str!("fixtures/hermes-browser.json")).unwrap();
    for (hidden, hex) in [
        (false, &fixtures.visibility_shown),
        (true, &fixtures.visibility_hidden),
    ] {
        let message = ControlMessage::ViewerVisibility { hidden };
        assert_eq!(message.encode(), bytes(hex));
        assert_eq!(ControlMessage::decode(&bytes(hex)).unwrap(), message);
    }
    let epoch = 0x0102030405060708;
    let frame_seq = 0x11223344;
    let begin = TileMessage::GpuBegin { epoch, frame_seq };
    assert_eq!(begin.encode(), bytes(&fixtures.gpu_begin));
    assert_eq!(
        TileMessage::decode(&bytes(&fixtures.gpu_begin)).unwrap(),
        begin
    );
    for (rejected, hex) in [(false, &fixtures.gpu_ack), (true, &fixtures.gpu_reject)] {
        let ack = TileMessage::GpuAck {
            epoch,
            frame_seq,
            rejected,
        };
        assert_eq!(ack.encode(), bytes(hex));
        assert_eq!(TileMessage::decode(&bytes(hex)).unwrap(), ack);
    }
    // The browser's tile-group test expands this Rust-produced compressed frame
    // and checks its three commands and every QOI pixel, using the same fixture.
    let wire = bytes(&fixtures.tile_group);
    let group = TileMessage::decode(&wire).unwrap();
    assert!(matches!(
        &group,
        TileMessage::Group {
            codec: 1,
            count: 3,
            raw_len: 326,
            ..
        }
    ));
    assert_eq!(group.encode(), wire);
}
