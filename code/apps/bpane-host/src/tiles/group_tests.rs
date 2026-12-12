use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::{unpack_tile_group, Frame};
use bpane_protocol::TileMessage;

use super::super::emitter::TileEmitter;
use super::super::{TileCoord, TileGrid};
use super::{dense_qoi, TileGrouper};

const W: usize = 320;
const H: usize = 192;

/// A BGRA frame like a page: white background, dark glyph-like strokes with
/// grey edges, a gradient panel and one flat block.
fn page() -> Vec<u8> {
    let mut frame = vec![0xFF; W * H * 4];
    for y in 0..H {
        for x in 0..W {
            let at = (y * W + x) * 4;
            let pixel: [u8; 4] = if x >= 192 && y >= 64 {
                [(x * 2) as u8, (y * 3) as u8, (x + y) as u8, 0xFF]
            } else if x < 64 && y >= 128 {
                [0x30, 0x60, 0x90, 0xFF]
            } else if (x / 3 + y / 7) % 5 == 0 && y % 16 < 12 {
                let edge = if x % 3 == 0 { 0x90 } else { 0x20 };
                [edge, edge, edge, 0xFF]
            } else {
                continue;
            };
            frame[at..at + 4].copy_from_slice(&pixel);
        }
    }
    frame
}

/// The emitter's batch for the whole page, as the capture thread sends it.
fn batch(frame: &[u8]) -> Vec<Frame> {
    let grid = TileGrid::new(W as u16, H as u16, 64);
    let coords: Vec<TileCoord> = (0..grid.rows)
        .flat_map(|row| (0..grid.cols).map(move |col| TileCoord::new(col, row)))
        .collect();
    let mut emitter = TileEmitter::new(grid.cols, grid.rows);
    emitter
        .emit_frame(frame, W * 4, &coords, &grid, 0, None, None)
        .tile_frames
}

/// What a viewer that unpacks groups applies: the frames in order with each
/// group replaced by its commands.
fn expanded(frames: &[Frame]) -> Vec<Frame> {
    let mut out = Vec::new();
    for frame in frames {
        match TileMessage::decode(&frame.payload) {
            Ok(TileMessage::Group {
                count,
                raw_len,
                data,
                ..
            }) => {
                // The viewer allocates only when the frame states this size.
                assert_eq!(
                    zstd::zstd_safe::get_frame_content_size(&data)
                        .ok()
                        .flatten(),
                    Some(u64::from(raw_len))
                );
                let raw = zstd::bulk::decompress(&data, raw_len as usize).unwrap();
                assert_eq!(raw.len(), raw_len as usize);
                for payload in unpack_tile_group(&raw, count).unwrap() {
                    out.push(Frame::new(ChannelId::Tiles, payload.to_vec()));
                }
            }
            _ => out.push(frame.clone()),
        }
    }
    out
}

fn wire_bytes(frames: &[Frame]) -> usize {
    frames.iter().map(|frame| 5 + frame.payload.len()).sum()
}

#[test]
fn a_grouped_batch_stands_for_exactly_the_same_commands_and_pixels() {
    let frame = page();
    let original = batch(&frame);
    let mut grouper = TileGrouper::new().unwrap();
    let grouped = grouper.group(original.clone());
    assert_eq!(expanded(&grouped), original);
    assert!(grouped.len() < original.len());
    assert!(wire_bytes(&grouped) < wire_bytes(&original));
    assert_eq!(grouper.grouped_bytes as usize, wire_bytes(&original) - 10);
    assert_eq!(grouper.group_bytes as usize, wire_bytes(&grouped) - 10);
    // Every QOI tile inside decodes to the page's pixels at its place.
    let mut qoi = 0;
    for command in expanded(&grouped) {
        if let Ok(TileMessage::Qoi { col, row, data, .. }) = TileMessage::decode(&command.payload) {
            let (header, rgba) = qoi::decode_to_vec(&data).unwrap();
            let (w, h) = (header.width as usize, header.height as usize);
            for y in 0..h {
                for x in 0..w {
                    let at = ((usize::from(row) * 64 + y) * W + usize::from(col) * 64 + x) * 4;
                    let bgra = &frame[at..at + 4];
                    let got = &rgba[(y * w + x) * 4..(y * w + x) * 4 + 4];
                    assert_eq!([bgra[2], bgra[1], bgra[0], bgra[3]], got);
                }
            }
            qoi += 1;
        }
    }
    assert!(qoi >= 6, "the page must exercise QOI tiles, got {qoi}");
}

#[test]
fn only_runs_of_draw_commands_are_grouped_and_order_is_kept() {
    let frame = page();
    let mut original = batch(&frame);
    let end = original.pop().unwrap();
    let middle = original.len() / 2;
    let mode = TileMessage::TileDrawMode {
        apply_offset: false,
    }
    .to_frame();
    original.insert(middle, mode.clone());
    original.push(end.clone());
    let grouped = TileGrouper::new().unwrap().group(original.clone());
    assert_eq!(expanded(&grouped), original);
    // Two runs, each a group, around the draw mode; BatchEnd stays last.
    assert_eq!(grouped.len(), 4);
    assert_eq!(grouped[1], mode);
    assert_eq!(grouped[3], end);
}

#[test]
fn small_or_incompressible_runs_stay_as_they_are() {
    let fill = |col| {
        TileMessage::Fill {
            col,
            row: 0,
            rgba: 1,
        }
        .to_frame()
    };
    let small = vec![
        fill(0),
        fill(1),
        TileMessage::BatchEnd { frame_seq: 3 }.to_frame(),
    ];
    assert_eq!(TileGrouper::new().unwrap().group(small.clone()), small);
    // Pseudo-random bytes do not compress: the run is sent as it was.
    let mut state = 0x2545_f491u32;
    let mut noise = || {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state as u8
    };
    let random: Vec<Frame> = (0..4)
        .map(|col| {
            TileMessage::Qoi {
                col,
                row: 0,
                hash: u64::from(col) + 1,
                data: (0..4000).map(|_| noise()).collect(),
            }
            .to_frame()
        })
        .collect();
    let mut grouper = TileGrouper::new().unwrap();
    assert_eq!(grouper.group(random.clone()), random);
    assert_eq!((grouper.grouped_bytes, grouper.group_bytes), (0, 0));
}

/// A QOI command whose image is `len` bytes for `width` x `height` pixels.
fn qoi_of(len: usize, width: u32, height: u32) -> Vec<u8> {
    let mut data = b"qoif".to_vec();
    data.extend_from_slice(&width.to_be_bytes());
    data.extend_from_slice(&height.to_be_bytes());
    data.resize(len, 0x6a);
    TileMessage::Qoi {
        col: 0,
        row: 0,
        hash: 1,
        data,
    }
    .to_frame()
    .payload
    .to_vec()
}

#[test]
fn a_tile_is_dense_from_one_and_a_half_image_bytes_a_pixel() {
    // 64x64 = 4096 pixels: dense from 6144 image bytes on.
    assert!(dense_qoi(&qoi_of(6144, 64, 64)));
    assert!(!dense_qoi(&qoi_of(6143, 64, 64)));
    // Edge tiles count their own pixels.
    assert!(dense_qoi(&qoi_of(48 * 2, 8, 8)));
    assert!(!dense_qoi(&qoi_of(48 * 2 - 1, 8, 8)));
    // Not a readable QOI command: not dense, so it is grouped as before.
    assert!(!dense_qoi(&qoi_of(6144, 0, 64)));
    assert!(!dense_qoi(&qoi_of(6144, 64, 0)));
    assert!(!dense_qoi(&qoi_of(6144, 64, 64)[..28]));
    assert!(!dense_qoi(&[0x04; 17]));
    assert!(!dense_qoi(&[]));
    let mut zstd = qoi_of(6144, 64, 64);
    zstd[0] = 0x0C;
    assert!(!dense_qoi(&zstd));
}

/// A tile of pseudo-random pixels, QOI at its densest.
fn noise_tile(col: u16) -> Frame {
    let mut state = 0x2545_f491u32 ^ u32::from(col);
    let rgba: Vec<u8> = (0..64 * 64)
        .flat_map(|_| {
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            [state as u8, (state >> 8) as u8, (state >> 16) as u8, 0xFF]
        })
        .collect();
    TileMessage::Qoi {
        col,
        row: 9,
        hash: 900 + u64::from(col),
        data: qoi::encode_to_vec(&rgba, 64, 64).unwrap(),
    }
    .to_frame()
}

#[test]
fn dense_tiles_leave_as_they_are_between_the_groups_around_them() {
    let frame = page();
    let mut original = batch(&frame);
    let end = original.pop().unwrap();
    let middle = original.len() / 2;
    original.insert(middle, noise_tile(1));
    original.insert(middle, noise_tile(0));
    original.push(end.clone());
    assert!(dense_qoi(&original[middle].payload));

    // The page's gradient panel is dense too.
    let dense: Vec<&Frame> = original
        .iter()
        .filter(|frame| dense_qoi(&frame.payload))
        .collect();
    assert!(dense.len() >= 4, "{} dense tiles", dense.len());

    let mut leaving = TileGrouper::leaving_dense_tiles().unwrap();
    let grouped = leaving.group(original.clone());
    assert_eq!(expanded(&grouped), original);
    assert!(wire_bytes(&grouped) < wire_bytes(&original));
    assert_eq!(grouped.last(), Some(&end));
    // Every dense tile leaves exactly as it was; no group holds one.
    let mut outside = 0;
    for frame in &grouped {
        match TileMessage::decode(&frame.payload) {
            Ok(TileMessage::Group { .. }) => {
                assert!(expanded(std::slice::from_ref(frame))
                    .iter()
                    .all(|member| !dense_qoi(&member.payload)));
            }
            _ if dense_qoi(&frame.payload) => outside += 1,
            _ => {}
        }
    }
    assert_eq!(outside, dense.len());
    let at = grouped
        .iter()
        .position(|frame| frame == &original[middle])
        .unwrap();
    assert_eq!(grouped[at + 1], original[middle + 1]);
    assert!(!leaving.holds(&original[middle]));

    // Grouping every tile puts them inside: one group and the batch end.
    let mut every = TileGrouper::new().unwrap();
    assert!(every.holds(&original[middle]));
    let all = every.group(original.clone());
    assert_eq!(expanded(&all), original);
    assert_eq!(all.len(), 2);
}
