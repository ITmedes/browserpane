use alloc::vec;
use alloc::vec::Vec;

use crate::TileMessage;

use super::super::{
    pack_tile_group, tile_group_member, unpack_tile_group, FrameError, MAX_TILE_GROUP_COMMANDS,
    MAX_TILE_GROUP_RAW_BYTES, TILE_GROUP_ZSTD,
};

fn members() -> Vec<Vec<u8>> {
    vec![
        TileMessage::Fill {
            col: 1,
            row: 2,
            rgba: 0xff10_2030,
        }
        .encode(),
        TileMessage::CacheHit {
            col: 3,
            row: 4,
            hash: 0x1234_5678_9abc_def0,
        }
        .encode(),
        TileMessage::Qoi {
            col: 5,
            row: 6,
            hash: 7,
            data: vec![0x71, 0x6f, 0x69, 0x66],
        }
        .encode(),
        TileMessage::Zstd {
            col: 7,
            row: 8,
            hash: 0,
            data: vec![0x28, 0xb5],
        }
        .encode(),
    ]
}

#[test]
fn group_header_round_trips() {
    let group = TileMessage::Group {
        codec: TILE_GROUP_ZSTD,
        count: 4,
        raw_len: 120,
        data: vec![1, 2, 3],
    };
    let bytes = group.encode();
    assert_eq!(&bytes[..12], &[0x0F, 1, 4, 0, 120, 0, 0, 0, 3, 0, 0, 0]);
    assert_eq!(TileMessage::decode(&bytes).unwrap(), group);
}

#[test]
fn group_header_rejects_values_outside_its_bounds() {
    let header = |codec: u8, count: u16, raw_len: u32, data: Vec<u8>| {
        TileMessage::decode(
            &TileMessage::Group {
                codec,
                count,
                raw_len,
                data,
            }
            .encode(),
        )
    };
    assert!(header(2, 1, 100, vec![1]).is_err());
    assert!(header(TILE_GROUP_ZSTD, 0, 100, vec![1]).is_err());
    assert!(header(
        TILE_GROUP_ZSTD,
        MAX_TILE_GROUP_COMMANDS + 1,
        1 << 20,
        vec![1]
    )
    .is_err());
    assert!(header(TILE_GROUP_ZSTD, 2, 9, vec![1]).is_err());
    assert!(header(TILE_GROUP_ZSTD, 1, MAX_TILE_GROUP_RAW_BYTES + 1, vec![1]).is_err());
    assert!(header(TILE_GROUP_ZSTD, 1, 100, vec![]).is_err());
    assert!(header(TILE_GROUP_ZSTD, 1, 100, vec![1]).is_ok());
    // Truncated before the data it declares.
    let mut short = TileMessage::Group {
        codec: TILE_GROUP_ZSTD,
        count: 1,
        raw_len: 100,
        data: vec![1, 2, 3],
    }
    .encode();
    short.pop();
    assert!(TileMessage::decode(&short).is_err());
}

#[test]
fn packed_members_unpack_to_the_same_payloads_in_order() {
    let members = members();
    let raw = pack_tile_group(members.iter().map(Vec::as_slice));
    let unpacked = unpack_tile_group(&raw, members.len() as u16).unwrap();
    assert_eq!(unpacked.len(), members.len());
    for (payload, member) in unpacked.iter().zip(&members) {
        assert_eq!(*payload, member.as_slice());
    }
}

#[test]
fn only_draw_commands_are_members() {
    assert!(members().iter().all(|member| tile_group_member(member)));
    for outside in [
        TileMessage::BatchEnd { frame_seq: 1 }.encode(),
        TileMessage::GridOffset {
            offset_x: 0,
            offset_y: 3,
        }
        .encode(),
        TileMessage::TileDrawMode {
            apply_offset: false,
        }
        .encode(),
        TileMessage::ScrollCopy {
            dx: 0,
            dy: 5,
            region_top: 0,
            region_bottom: 100,
            region_right: 100,
        }
        .encode(),
        TileMessage::VideoRegion {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        }
        .encode(),
        TileMessage::Group {
            codec: TILE_GROUP_ZSTD,
            count: 1,
            raw_len: 100,
            data: vec![1],
        }
        .encode(),
    ] {
        assert!(!tile_group_member(&outside));
        let raw = pack_tile_group([members()[0].as_slice(), outside.as_slice()]);
        assert!(unpack_tile_group(&raw, 2).is_err());
    }
}

#[test]
fn unpack_rejects_wrong_counts_truncation_and_leftovers() {
    let members = members();
    let raw = pack_tile_group(members.iter().map(Vec::as_slice));
    assert!(unpack_tile_group(&raw, 3).is_err());
    assert!(unpack_tile_group(&raw, 5).is_err());
    assert!(unpack_tile_group(&raw[..raw.len() - 1], 4).is_err());
    assert!(unpack_tile_group(&raw[..2], 1).is_err());
    let mut longer = raw.clone();
    longer.push(0);
    assert!(matches!(
        unpack_tile_group(&longer, 4),
        Err(FrameError::TrailingData(1))
    ));
    // An empty member and a member that does not decode.
    assert!(unpack_tile_group(&[0, 0, 0, 0], 1).is_err());
    assert!(unpack_tile_group(&pack_tile_group([&[0x04, 1, 0][..]]), 1).is_err());
    assert!(unpack_tile_group(&[], 1).is_err());
}
