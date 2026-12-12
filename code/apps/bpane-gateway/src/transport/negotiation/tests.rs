use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::{ClientHello, Frame, NegotiationMessage, ProtocolCapability};
use bpane_protocol::{
    AudioFrame, ClientAccessFlags, ClipboardMessage, ControlMessage, CursorMessage, FileMessage,
    InputMessage, MouseButton, SessionFlags, VideoTileInfo,
};

use super::*;

/// Every protocol mode whose capability set changes a delivery decision.
pub(in crate::transport) fn protocol_modes() -> Vec<ConnectionProtocol> {
    let supported: Vec<u16> = gateway_protocol_support()
        .capabilities()
        .iter()
        .map(|capability| capability.id())
        .collect();
    let mut selections = vec![vec![], supported.clone()];
    for capability in ProtocolCapability::ALL {
        selections.push(vec![capability.id()]);
        selections.push(
            supported
                .iter()
                .copied()
                .filter(|id| *id != capability.id())
                .collect(),
        );
    }
    selections.push(vec![
        ProtocolCapability::H264Video.id(),
        ProtocolCapability::RoiVideo.id(),
    ]);
    selections.sort();
    selections.dedup();
    let mut modes = vec![ConnectionProtocol::Legacy];
    // Combinations that violate a capability dependency are not selectable.
    modes.extend(
        selections
            .into_iter()
            .filter_map(|capabilities| ServerSelection::new(1, capabilities).ok())
            .map(|selection| ConnectionProtocol::V1 { selection }),
    );
    assert!(modes.len() > 20, "capability matrix collapsed");
    modes
}

fn video_frame(is_keyframe: bool, data: Vec<u8>, tile_info: Option<VideoTileInfo>) -> Frame {
    Frame::new(
        ChannelId::Video,
        VideoDatagram {
            nal_id: 9,
            fragment_seq: 0,
            fragment_total: 1,
            is_keyframe,
            pts_us: 1_000,
            data,
            tile_info,
        }
        .encode(),
    )
}

/// One well-formed frame of every kind the host or hub can emit (and of the
/// client-only kinds it must never deliver), with bulk payloads both below
/// and above the size at which the egress path shares the payload buffer.
pub(in crate::transport) fn host_frame_corpus() -> Vec<Frame> {
    let bulk = |len: usize| (0..len).map(|i| (i % 251) as u8).collect::<Vec<u8>>();
    let audio = |data: Vec<u8>| {
        AudioFrame {
            seq: 3,
            timestamp_us: 4,
            data,
        }
        .to_frame_out()
    };
    let tagged_audio = |codec: u8, len: usize| {
        let mut data = b"WRA1".to_vec();
        data.push(codec);
        data.extend(bulk(len));
        audio(data)
    };
    let tile_info = VideoTileInfo {
        tile_x: 64,
        tile_y: 128,
        tile_w: 640,
        tile_h: 360,
        screen_w: 1280,
        screen_h: 720,
    };
    let mut scroll_stats = vec![7u8; 1 + 23 * 4];
    scroll_stats[0] = 0x0A;
    let mut frames = vec![
        TileMessage::GridConfig {
            tile_size: 64,
            cols: 20,
            rows: 12,
            screen_w: 1280,
            screen_h: 720,
        }
        .to_frame(),
        TileMessage::CacheHit {
            col: 1,
            row: 2,
            hash: 3,
        }
        .to_frame(),
        TileMessage::CacheMiss {
            frame_seq: 1,
            col: 1,
            row: 2,
            hash: 3,
        }
        .to_frame(),
        TileMessage::Fill {
            col: 1,
            row: 2,
            rgba: 0xFF11_2233,
        }
        .to_frame(),
        TileMessage::VideoRegion {
            x: 0,
            y: 80,
            w: 640,
            h: 360,
        }
        .to_frame(),
        TileMessage::BatchEnd { frame_seq: 42 }.to_frame(),
        TileMessage::ScrollCopy {
            dx: 0,
            dy: -13,
            region_top: 80,
            region_bottom: 720,
            region_right: 1280,
        }
        .to_frame(),
        TileMessage::GridOffset {
            offset_x: 0,
            offset_y: 13,
        }
        .to_frame(),
        TileMessage::TileDrawMode { apply_offset: true }.to_frame(),
        Frame::new(ChannelId::Tiles, scroll_stats),
        TileMessage::GpuBegin {
            epoch: 5,
            frame_seq: 6,
        }
        .to_frame(),
        TileMessage::GpuAck {
            epoch: 5,
            frame_seq: 6,
            rejected: true,
        }
        .to_frame(),
        ControlMessage::ResolutionRequest {
            width: 1280,
            height: 720,
        }
        .to_frame(),
        ControlMessage::ResolutionAck {
            width: 1280,
            height: 720,
        }
        .to_frame(),
        ControlMessage::SessionReady {
            version: 1,
            flags: SessionFlags::all(),
        }
        .to_frame(),
        ControlMessage::Ping {
            seq: 1,
            timestamp_ms: 2,
        }
        .to_frame(),
        ControlMessage::Pong {
            seq: 1,
            timestamp_ms: 2,
        }
        .to_frame(),
        ControlMessage::KeyboardLayoutInfo {
            layout_hint: [b'd'; 32],
        }
        .to_frame(),
        ControlMessage::BitrateHint {
            target_bps: 2_000_000,
        }
        .to_frame(),
        ControlMessage::ResolutionLocked {
            width: 1280,
            height: 720,
        }
        .to_frame(),
        ControlMessage::ClientAccessState {
            flags: ClientAccessFlags::VIEW_ONLY | ClientAccessFlags::RESIZE_LOCKED,
            width: 1280,
            height: 720,
        }
        .to_frame(),
        NegotiationMessage::ProtocolReject(ProtocolFailure::UnexpectedProtocolFrame).to_frame(),
        CursorMessage::CursorMove { x: 10, y: 20 }.to_frame(),
        FileMessage::FileHeader {
            id: 1,
            filename: Box::new([b'f'; 256]),
            size: 5_000,
            mime: Box::new([b'm'; 64]),
        }
        .to_frame(ChannelId::FileDown),
        FileMessage::FileComplete { id: 1 }.to_frame(ChannelId::FileDown),
        InputMessage::MouseMove { x: 1, y: 2 }.to_frame(),
        InputMessage::MouseButton {
            button: MouseButton::Left,
            down: true,
            x: 1,
            y: 2,
        }
        .to_frame(),
        Frame::new(ChannelId::AudioIn, tagged_audio(0x02, 8).payload),
        Frame::new(ChannelId::VideoIn, bulk(40)),
        audio(vec![0x02, 0xAA]),
        audio(vec![]),
    ];
    for len in [0, 3, 40, 5_000] {
        frames.extend([
            TileMessage::Qoi {
                col: 1,
                row: 2,
                hash: 3,
                data: bulk(len),
            }
            .to_frame(),
            TileMessage::Zstd {
                col: 1,
                row: 2,
                hash: 3,
                data: bulk(len),
            }
            .to_frame(),
            // Its header only: delivery does not look into the data.
            TileMessage::Group {
                codec: 1,
                count: 2,
                raw_len: 40,
                data: bulk(len.max(1)),
            }
            .to_frame(),
            CursorMessage::CursorShape {
                width: 32,
                height: 32,
                hotspot_x: 1,
                hotspot_y: 2,
                data: bulk(len),
            }
            .to_frame(),
            ClipboardMessage::Text { content: bulk(len) }.to_frame(),
            FileMessage::FileChunk {
                id: 1,
                seq: 2,
                data: bulk(len),
            }
            .to_frame(ChannelId::FileDown),
            FileMessage::FileChunk {
                id: 1,
                seq: 2,
                data: bulk(len),
            }
            .to_frame(ChannelId::FileUp),
            tagged_audio(0x00, len),
            tagged_audio(0x01, len),
            tagged_audio(0x02, len),
            tagged_audio(0x03, len),
            video_frame(true, bulk(len), None),
            video_frame(false, bulk(len), None),
            video_frame(true, bulk(len), Some(tile_info)),
            video_frame(false, bulk(len), Some(tile_info)),
        ]);
    }
    frames
}

/// The corpus plus the malformed neighbours of every frame: each truncation,
/// trailing bytes (including a fake video tile flag), a wrong leading tag and
/// a declared bulk length that is off by one in either direction.
fn host_frame_corpus_with_malformed_variants() -> Vec<Frame> {
    let mut frames = Vec::new();
    for frame in host_frame_corpus() {
        let payload = frame.payload.to_vec();
        let mut variant = |payload: Vec<u8>| frames.push(Frame::new(frame.channel, payload));
        let cuts: Vec<usize> = if payload.len() <= 512 {
            (0..payload.len()).collect()
        } else {
            (0..40).chain(payload.len() - 3..payload.len()).collect()
        };
        for cut in cuts {
            variant(payload[..cut].to_vec());
        }
        for trailing in [&[0x00][..], &[0x01], &[0x01; 12], &[0x01; 13], &[0x00; 13]] {
            variant([&payload[..], trailing].concat());
        }
        for tag in (0x00..=0x10).chain([0xFF]) {
            if payload.first().is_some_and(|first| *first != tag) {
                let mut retagged = payload.clone();
                retagged[0] = tag;
                variant(retagged);
            }
        }
        // Every 4-byte window that could be a bulk length prefix.
        for offset in [1, 7, 9, 12, 13, 17] {
            for delta in [1u32, u32::MAX, 0x8000_0000] {
                if let Some(field) = payload.get(offset..offset + 4) {
                    let length = u32::from_le_bytes([field[0], field[1], field[2], field[3]]);
                    let mut relabelled = payload.clone();
                    relabelled[offset..offset + 4]
                        .copy_from_slice(&length.wrapping_add(delta).to_le_bytes());
                    variant(relabelled);
                }
            }
        }
        variant(payload);
    }
    frames
}

#[test]
fn structural_bulk_classification_matches_the_full_decode_for_every_frame() {
    let frames = host_frame_corpus_with_malformed_variants();
    let (mut delivered, mut suppressed, mut failed, mut structural) = (0, 0, 0, 0);
    for protocol in protocol_modes() {
        for frame in &frames {
            let decoded = protocol.decoded_frame_delivery(frame);
            assert_eq!(
                protocol.server_frame_delivery(frame),
                decoded,
                "{protocol:?} channel {:?} payload {:02x?}",
                frame.channel,
                &frame.payload[..frame.payload.len().min(40)]
            );
            let legacy_passthrough =
                protocol == ConnectionProtocol::Legacy && frame.channel != ChannelId::Tiles;
            if !legacy_passthrough {
                if let Some(fast) = protocol.bulk_frame_delivery(frame) {
                    assert_eq!(fast, decoded);
                    structural += 1;
                }
            }
            match decoded {
                Ok(true) => delivered += 1,
                Ok(false) => suppressed += 1,
                Err(_) => failed += 1,
            }
        }
    }
    // The comparison is only meaningful if it exercised every outcome and the
    // structural path itself, not just the decode fallback.
    assert!(delivered > 1_000 && suppressed > 1_000 && failed > 1_000 && structural > 1_000);
}

#[test]
fn bulk_tile_payloads_are_classified_without_decoding_them() {
    let protocol = ConnectionProtocol::Legacy;
    for tile in [
        TileMessage::Qoi {
            col: 1,
            row: 2,
            hash: 3,
            data: vec![9; 4_096],
        },
        TileMessage::Zstd {
            col: 1,
            row: 2,
            hash: 3,
            data: vec![9; 4_096],
        },
    ] {
        let frame = tile.to_frame();
        assert_eq!(protocol.bulk_frame_delivery(&frame), Some(Ok(true)));
        let mut truncated = frame.payload.to_vec();
        truncated.pop();
        assert_eq!(
            protocol.server_frame_delivery(&Frame::new(ChannelId::Tiles, truncated)),
            Err(ProtocolFailure::UnexpectedProtocolFrame),
            "a pixel payload shorter than declared still fails the viewer closed"
        );
    }
    // Small dependent commands keep the full decode and its field validation.
    assert_eq!(
        protocol.bulk_frame_delivery(&TileMessage::BatchEnd { frame_seq: 1 }.to_frame()),
        None
    );
}

fn encoded_hello(required: Vec<u16>, optional: Vec<u16>) -> Vec<u8> {
    ClientHello::new(vec![1], required, optional)
        .unwrap()
        .to_frame()
        .encode()
        .to_vec()
}

#[test]
fn chunked_v1_hello_selects_highest_common_capability_subset() {
    let bytes = encoded_hello(
        vec![ProtocolCapability::ClipboardText.id()],
        vec![ProtocolCapability::FileTransfer.id(), 0x00FF],
    );
    let mut state = GatewayNegotiation::new(true);

    assert_eq!(state.ingest(&bytes[..4]).unwrap(), None);
    let decision = state.ingest(&bytes[4..]).unwrap().unwrap();
    let HandshakeDecision::Negotiated(selection) = decision else {
        panic!("expected negotiated v1");
    };

    assert_eq!(selection.selected_version(), 1);
    assert_eq!(
        selection.capabilities(),
        &[
            ProtocolCapability::ClipboardText.id(),
            ProtocolCapability::FileTransfer.id()
        ]
    );
}

#[test]
fn malformed_hello_never_falls_back_to_legacy() {
    let malformed = Frame::new(ChannelId::Control, vec![0x0A, 2, 1, 0, 1, 0, 0, 0]).encode();
    let mut state = GatewayNegotiation::new(true);

    assert_eq!(
        state.ingest(&malformed),
        Err(ProtocolFailure::MalformedProtocolHello)
    );
}

#[test]
fn negotiated_hello_rejects_coalesced_application_frame() {
    let mut bytes = encoded_hello(vec![], vec![]);
    bytes.extend_from_slice(
        &ControlMessage::ResolutionRequest {
            width: 1280,
            height: 720,
        }
        .to_frame()
        .encode(),
    );
    let mut state = GatewayNegotiation::new(true);

    assert_eq!(
        state.ingest(&bytes),
        Err(ProtocolFailure::UnexpectedProtocolFrame)
    );
}

#[test]
fn checked_legacy_resize_is_preserved_only_when_enabled() {
    let resize = ControlMessage::ResolutionRequest {
        width: 1280,
        height: 720,
    }
    .to_frame();
    let encoded = resize.encode();

    let mut enabled = GatewayNegotiation::new(true);
    assert_eq!(
        enabled.ingest(&encoded).unwrap(),
        Some(HandshakeDecision::Legacy(resize))
    );

    let mut disabled = GatewayNegotiation::new(false);
    assert_eq!(
        disabled.ingest(&encoded),
        Err(ProtocolFailure::ProtocolDowngradeRefused)
    );
}

#[test]
fn checked_legacy_selection_preserves_coalesced_following_frames() {
    let resize = ControlMessage::ResolutionRequest {
        width: 1280,
        height: 720,
    }
    .to_frame();
    let ping = ControlMessage::Ping {
        seq: 7,
        timestamp_ms: 11,
    }
    .to_frame();
    let mut bytes = resize.encode().to_vec();
    bytes.extend_from_slice(&ping.encode());
    let mut state = GatewayNegotiation::new(true);

    assert_eq!(
        state.ingest(&bytes).unwrap(),
        Some(HandshakeDecision::Legacy(resize))
    );
    assert_eq!(state.into_pending_bytes(), ping.encode());
}

#[test]
fn checked_legacy_selection_preserves_partial_following_frame() {
    let resize = ControlMessage::ResolutionRequest {
        width: 1280,
        height: 720,
    }
    .to_frame();
    let ping = ControlMessage::Ping {
        seq: 7,
        timestamp_ms: 11,
    }
    .to_frame();
    let ping_wire = ping.encode();
    let mut bytes = resize.encode().to_vec();
    bytes.extend_from_slice(&ping_wire[..6]);
    let mut state = GatewayNegotiation::new(true);

    assert_eq!(
        state.ingest(&bytes).unwrap(),
        Some(HandshakeDecision::Legacy(resize))
    );
    assert_eq!(state.into_pending_bytes(), ping_wire[..6]);
}

#[test]
fn silent_timeout_never_falls_back_to_legacy() {
    let enabled = GatewayNegotiation::new(true);
    assert_eq!(
        enabled.on_timeout(),
        Err(ProtocolFailure::ProtocolHandshakeTimeout)
    );

    let disabled = GatewayNegotiation::new(false);
    assert_eq!(
        disabled.on_timeout(),
        Err(ProtocolFailure::ProtocolHandshakeTimeout)
    );
}

#[test]
fn partial_hello_times_out_without_legacy_fallback() {
    let mut state = GatewayNegotiation::new(true);
    assert_eq!(state.ingest(&[ChannelId::Control.as_u8()]).unwrap(), None);
    assert_eq!(
        state.on_timeout(),
        Err(ProtocolFailure::ProtocolHandshakeTimeout)
    );
}

#[test]
fn oversized_and_pending_limit_headers_have_fixed_outcomes() {
    let mut oversized = GatewayNegotiation::new(true);
    let declared_too_large = (16_u32 * 1024 * 1024 + 1).to_le_bytes();
    let mut bytes = vec![ChannelId::Control.as_u8()];
    bytes.extend_from_slice(&declared_too_large);
    assert_eq!(
        oversized.ingest(&bytes),
        Err(ProtocolFailure::ProtocolFrameTooLarge)
    );

    let mut pending = GatewayNegotiation::new(true);
    let mut bytes = vec![ChannelId::Control.as_u8()];
    bytes.extend_from_slice(&149_u32.to_le_bytes());
    assert_eq!(
        pending.ingest(&bytes),
        Err(ProtocolFailure::ProtocolPendingBufferLimit)
    );

    let mut coalesced = GatewayNegotiation::new(true);
    let resize = ControlMessage::ResolutionRequest {
        width: 1280,
        height: 720,
    }
    .to_frame()
    .encode();
    let mut bytes = resize.to_vec();
    bytes.resize(super::MAX_NEGOTIATION_PENDING_BYTES + 1, 0);
    assert_eq!(
        coalesced.ingest(&bytes),
        Err(ProtocolFailure::ProtocolPendingBufferLimit)
    );
}

#[test]
fn unsupported_and_missing_required_capabilities_are_typed() {
    let unsupported = ClientHello::new(vec![2], vec![], vec![])
        .unwrap()
        .to_frame()
        .encode();
    let mut state = GatewayNegotiation::new(true);
    assert_eq!(
        state.ingest(&unsupported),
        Err(ProtocolFailure::UnsupportedProtocolVersion)
    );

    let required_pcm = encoded_hello(vec![ProtocolCapability::AudioPcmS16Le.id()], vec![]);
    let mut state = GatewayNegotiation::new(true);
    assert_eq!(
        state.ingest(&required_pcm),
        Err(ProtocolFailure::RequiredProtocolCapabilityMissing)
    );
}

#[test]
fn negotiated_client_direction_capability_and_duplicate_rules_are_enforced() {
    let protocol = ConnectionProtocol::V1 {
        selection: ServerSelection::new(1, vec![ProtocolCapability::ExtendedKeyboard.id()])
            .unwrap(),
    };
    let core = InputMessage::MouseMove { x: 1, y: 2 }.to_frame();
    assert_eq!(protocol.validate_client_frame(&core), Ok(()));

    let clipboard = Frame::new(ChannelId::Clipboard, vec![0x01, 0, 0, 0, 0]);
    assert_eq!(
        protocol.validate_client_frame(&clipboard),
        Err(ProtocolFailure::UnexpectedProtocolFrame)
    );

    let server_only = ControlMessage::SessionReady {
        version: 1,
        flags: SessionFlags::empty(),
    }
    .to_frame();
    assert_eq!(
        protocol.validate_client_frame(&server_only),
        Err(ProtocolFailure::UnexpectedProtocolFrame)
    );

    let duplicate = ClientHello::new(vec![1], vec![], vec![])
        .unwrap()
        .to_frame();
    assert_eq!(
        protocol.validate_client_frame(&duplicate),
        Err(ProtocolFailure::UnexpectedProtocolFrame)
    );

    let microphone_protocol = ConnectionProtocol::V1 {
        selection: ServerSelection::new(1, vec![ProtocolCapability::MicrophoneOpus.id()]).unwrap(),
    };
    let microphone = AudioFrame {
        seq: 1,
        timestamp_us: 2,
        data: vec![b'W', b'R', b'A', b'1', 0x02, 0xAA],
    }
    .to_frame_in();
    assert_eq!(
        microphone_protocol.validate_client_frame(&microphone),
        Ok(())
    );

    let untagged_microphone = AudioFrame {
        seq: 1,
        timestamp_us: 2,
        data: vec![0x02, 0xAA],
    }
    .to_frame_in();
    assert_eq!(
        microphone_protocol.validate_client_frame(&untagged_microphone),
        Err(ProtocolFailure::UnexpectedProtocolFrame)
    );
}

#[test]
fn session_ready_version_and_flags_stay_within_negotiated_upper_bound() {
    let protocol = ConnectionProtocol::V1 {
        selection: ServerSelection::new(
            1,
            vec![
                ProtocolCapability::AudioOpus.id(),
                ProtocolCapability::ClipboardText.id(),
            ],
        )
        .unwrap(),
    };
    let host_ready = ControlMessage::SessionReady {
        version: 2,
        flags: SessionFlags::all(),
    }
    .to_frame();

    let normalized = protocol.normalize_session_ready(&host_ready);
    assert_eq!(
        ControlMessage::decode(&normalized.payload).unwrap(),
        ControlMessage::SessionReady {
            version: 1,
            flags: SessionFlags::AUDIO | SessionFlags::CLIPBOARD,
        }
    );
}

#[test]
fn outbound_audio_codec_and_server_direction_are_gated() {
    let protocol = ConnectionProtocol::V1 {
        selection: ServerSelection::new(1, vec![ProtocolCapability::AudioOpus.id()]).unwrap(),
    };
    let opus = AudioFrame {
        seq: 1,
        timestamp_us: 2,
        data: vec![b'W', b'R', b'A', b'1', 0x02, 0xAA],
    }
    .to_frame_out();
    let pcm = AudioFrame {
        seq: 1,
        timestamp_us: 2,
        data: vec![b'W', b'R', b'A', b'1', 0x00, 0xAA],
    }
    .to_frame_out();
    let untagged = AudioFrame {
        seq: 1,
        timestamp_us: 2,
        data: vec![0x02, 0xAA],
    }
    .to_frame_out();

    assert!(protocol.allows_server_frame(&opus));
    assert!(!protocol.allows_server_frame(&pcm));
    assert!(!protocol.allows_server_frame(&untagged));
    assert!(!protocol.allows_server_frame(&InputMessage::MouseMove { x: 1, y: 2 }.to_frame()));
    assert!(!protocol.allows_server_frame(
        &NegotiationMessage::ProtocolReject(ProtocolFailure::UnexpectedProtocolFrame).to_frame()
    ));
}

#[test]
fn dependent_tile_commands_fail_closed_when_not_negotiated() {
    let protocol = ConnectionProtocol::V1 {
        selection: ServerSelection::new(1, vec![]).unwrap(),
    };
    for tile in [
        TileMessage::CacheHit {
            col: 0,
            row: 1,
            hash: 7,
        },
        TileMessage::GridOffset {
            offset_x: 0,
            offset_y: 13,
        },
        TileMessage::TileDrawMode {
            apply_offset: false,
        },
        TileMessage::ScrollCopy {
            dx: 0,
            dy: -13,
            region_top: 80,
            region_bottom: 720,
            region_right: 1280,
        },
        TileMessage::Zstd {
            col: 0,
            row: 1,
            hash: 7,
            data: vec![1],
        },
        TileMessage::VideoRegion {
            x: 0,
            y: 80,
            w: 640,
            h: 360,
        },
    ] {
        assert_eq!(
            protocol.server_frame_delivery(&tile.to_frame()),
            Err(ProtocolFailure::UnexpectedProtocolFrame)
        );
    }
    assert_eq!(
        protocol.server_frame_delivery(&TileMessage::BatchEnd { frame_seq: 1 }.to_frame()),
        Ok(true)
    );
}

#[test]
fn malformed_tile_stops_delivery_before_a_misleading_batch_end() {
    for protocol in [
        ConnectionProtocol::Legacy,
        ConnectionProtocol::V1 {
            selection: ServerSelection::new(1, vec![]).unwrap(),
        },
    ] {
        for payload in [vec![], vec![0x03, 0, 0], vec![0xFF]] {
            let frames = [
                TileMessage::Fill {
                    col: 0,
                    row: 0,
                    rgba: 0xFF112233,
                }
                .to_frame(),
                Frame::new(ChannelId::Tiles, payload),
                TileMessage::BatchEnd { frame_seq: 1 }.to_frame(),
            ];
            let mut delivered = 0;
            let outcome = frames.iter().try_for_each(|frame| {
                if protocol.server_frame_delivery(frame)? {
                    delivered += 1;
                }
                Ok::<_, ProtocolFailure>(())
            });
            assert_eq!(outcome, Err(ProtocolFailure::UnexpectedProtocolFrame));
            assert_eq!(delivered, 1, "never commit the incomplete dependent batch");
        }
    }
}

#[test]
fn optional_audio_video_and_scroll_telemetry_are_still_filterable() {
    let protocol = ConnectionProtocol::V1 {
        selection: ServerSelection::new(1, vec![]).unwrap(),
    };
    let video = VideoDatagram {
        nal_id: 1,
        fragment_seq: 0,
        fragment_total: 1,
        is_keyframe: true,
        pts_us: 100,
        data: vec![0, 0, 1, 0x65],
        tile_info: None,
    };
    assert_eq!(
        protocol.server_frame_delivery(&Frame::new(ChannelId::Video, video.encode())),
        Ok(false)
    );
    assert_eq!(
        protocol.server_frame_delivery(
            &AudioFrame {
                seq: 1,
                timestamp_us: 100,
                data: vec![b'W', b'R', b'A', b'1', 0x02, 0],
            }
            .to_frame_out()
        ),
        Ok(false)
    );
    let mut stats = vec![0; 1 + 23 * 4];
    stats[0] = 0x0A;
    assert_eq!(
        protocol.server_frame_delivery(&Frame::new(ChannelId::Tiles, stats)),
        Ok(false)
    );
}

#[test]
fn fully_negotiated_scroll_and_repair_commands_remain_deliverable() {
    let protocol = ConnectionProtocol::V1 {
        selection: ServerSelection::new(
            1,
            vec![
                ProtocolCapability::TileZstd.id(),
                ProtocolCapability::TileCache.id(),
                ProtocolCapability::TileScroll.id(),
            ],
        )
        .unwrap(),
    };
    for tile in [
        TileMessage::GridConfig {
            tile_size: 64,
            cols: 20,
            rows: 12,
            screen_w: 1280,
            screen_h: 720,
        },
        TileMessage::GridOffset {
            offset_x: 0,
            offset_y: 13,
        },
        TileMessage::TileDrawMode { apply_offset: true },
        TileMessage::Zstd {
            col: 1,
            row: 2,
            hash: 7,
            data: vec![1, 2],
        },
        TileMessage::CacheHit {
            col: 1,
            row: 3,
            hash: 7,
        },
        TileMessage::BatchEnd { frame_seq: 42 },
    ] {
        assert_eq!(protocol.server_frame_delivery(&tile.to_frame()), Ok(true));
        assert_eq!(
            ConnectionProtocol::Legacy.server_frame_delivery(&tile.to_frame()),
            Ok(true)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn protocol_failure_closes_even_when_a_slow_viewer_holds_the_stream_lock() {
    let stream = Mutex::new(());
    let held_by_slow_writer = stream.lock().await;
    let started = tokio::time::Instant::now();
    let mut closed = false;
    finish_protocol_rejection(
        async {
            let _lock = stream.lock().await;
        },
        || closed = true,
    )
    .await;
    assert!(closed);
    assert_eq!(started.elapsed(), PROTOCOL_REJECT_DRAIN_TIMEOUT);
    drop(held_by_slow_writer);
}

#[tokio::test(start_paused = true)]
async fn successful_protocol_reject_closes_without_waiting_for_the_deadline() {
    let started = tokio::time::Instant::now();
    let mut closed = false;
    finish_protocol_rejection(async {}, || closed = true).await;
    assert!(closed);
    assert_eq!(started.elapsed(), Duration::ZERO);
}
