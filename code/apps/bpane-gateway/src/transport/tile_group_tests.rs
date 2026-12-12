use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::{pack_tile_group, Frame, TILE_GROUP_ZSTD};
use bpane_protocol::TileMessage;

use super::{expand_tile_group, is_tile_group, offers_tile_groups};

fn members() -> Vec<Frame> {
    vec![
        TileMessage::Fill {
            col: 0,
            row: 0,
            rgba: 0xff00_00ff,
        }
        .to_frame(),
        TileMessage::Qoi {
            col: 1,
            row: 0,
            hash: 9,
            data: vec![7; 300],
        }
        .to_frame(),
        TileMessage::CacheHit {
            col: 2,
            row: 0,
            hash: 9,
        }
        .to_frame(),
    ]
}

pub(crate) fn group_of(frames: &[Frame]) -> Frame {
    let raw = pack_tile_group(frames.iter().map(|frame| &frame.payload[..]));
    TileMessage::Group {
        codec: TILE_GROUP_ZSTD,
        count: frames.len() as u16,
        raw_len: raw.len() as u32,
        data: zstd::bulk::compress(&raw, 1).unwrap(),
    }
    .to_frame()
}

#[test]
fn the_offer_is_one_exact_query_parameter() {
    assert!(offers_tile_groups("/session?token=a&tile_group=zstd&_=1"));
    assert!(offers_tile_groups("/session?tile_group=zstd"));
    assert!(!offers_tile_groups("/session?token=a&tile_group=lz4"));
    assert!(!offers_tile_groups("/session?token=a&x_tile_group=zstd"));
    assert!(!offers_tile_groups("/session/tile_group=zstd"));
}

#[test]
fn a_group_expands_to_its_frames_in_order() {
    let members = members();
    let group = group_of(&members);
    assert!(is_tile_group(&group));
    assert!(!members.iter().any(is_tile_group));
    assert_eq!(expand_tile_group(&group).unwrap(), members);
}

#[test]
fn groups_between_commands_sent_as_they_are_expand_in_place() {
    // A host that leaves dense tiles out of groups sends a batch like this:
    // a group, a tile on its own, another group, the batch end. Expanded
    // frame by frame, as for a viewer that did not offer groups, it is the
    // batch the host would have sent without groups.
    let dense = TileMessage::Qoi {
        col: 3,
        row: 0,
        hash: 11,
        data: vec![0xfe; 6200],
    }
    .to_frame();
    let end = TileMessage::BatchEnd { frame_seq: 4 }.to_frame();
    let before = members();
    let after: Vec<Frame> = members().into_iter().rev().collect();
    let sent = [
        group_of(&before),
        dense.clone(),
        group_of(&after),
        end.clone(),
    ];
    let mut expanded = Vec::new();
    for frame in &sent {
        if is_tile_group(frame) {
            expanded.extend(expand_tile_group(frame).unwrap());
        } else {
            expanded.push(frame.clone());
        }
    }
    let plain: Vec<Frame> = before
        .into_iter()
        .chain([dense])
        .chain(after)
        .chain([end])
        .collect();
    assert_eq!(expanded, plain);
}

#[test]
fn a_group_that_does_not_expand_is_an_error() {
    let members = members();
    let raw = pack_tile_group(members.iter().map(|frame| &frame.payload[..]));
    let group = |count: u16, raw_len: u32, data: Vec<u8>| {
        TileMessage::Group {
            codec: TILE_GROUP_ZSTD,
            count,
            raw_len,
            data,
        }
        .to_frame()
    };
    let packed = zstd::bulk::compress(&raw, 1).unwrap();
    // Declared shorter or longer than the data, a wrong count, not zstd.
    assert!(expand_tile_group(&group(3, raw.len() as u32 - 1, packed.clone())).is_err());
    assert!(expand_tile_group(&group(3, raw.len() as u32 + 1, packed.clone())).is_err());
    assert!(expand_tile_group(&group(2, raw.len() as u32, packed.clone())).is_err());
    assert!(expand_tile_group(&group(3, raw.len() as u32, vec![1, 2, 3])).is_err());
    // A group inside a group.
    let nested = group_of(&members);
    let inner = pack_tile_group([&nested.payload[..]]);
    let outer = group(
        1,
        inner.len() as u32,
        zstd::bulk::compress(&inner, 1).unwrap(),
    );
    assert!(expand_tile_group(&outer).is_err());
    // Not a group at all.
    assert!(expand_tile_group(&Frame::new(ChannelId::Tiles, vec![0x06, 1, 0, 0, 0])).is_err());
}
