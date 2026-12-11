//! GPU video control and encoded-output boundary. Never reads image pixels.
use crate::cdp_video::{HintRegionKind, PageHintState};
use anyhow::{ensure, Context};
use bpane_protocol::channel::ChannelId;
use bpane_protocol::frame::Frame;
use bpane_protocol::{VideoDatagram, VideoTileInfo};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

// Cover two bounded 450 ms probe attempts plus polling/scheduling jitter.
// Explicit hide/exit/move observations still revoke immediately; repeated
// reads of one sample never renew its age.
const HINT_FRESHNESS: Duration = Duration::from_millis(1200);

/// Why the last hint command carried no region, or that it carried one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintGate {
    Sent,
    /// No visible page: no hint yet, a withdrawn one, or a hidden tab.
    Hidden,
    /// The followed target was not the active tab.
    Ambiguous,
    /// The page reported no playing video large enough.
    NoVideo,
    /// The page has not been probed for HINT_FRESHNESS.
    Stale,
    /// The region left too little inside the frame.
    Small,
    /// The region is new or moved and was not yet seen twice.
    Unstable,
}

impl HintGate {
    const ALL: [Self; 7] = [
        Self::Sent,
        Self::Hidden,
        Self::Ambiguous,
        Self::NoVideo,
        Self::Stale,
        Self::Small,
        Self::Unstable,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Sent => "sent",
            Self::Hidden => "hidden",
            Self::Ambiguous => "ambiguous",
            Self::NoVideo => "noVideo",
            Self::Stale => "stale",
            Self::Small => "small",
            Self::Unstable => "unstable",
        }
    }
}

pub struct HintTracker {
    sequence: u64,
    changed_at: Instant,
    candidate: Option<[u16; 4]>,
    stable: u8,
    gate: HintGate,
}
impl HintTracker {
    pub fn new(now: Instant) -> Self {
        Self {
            sequence: 0,
            changed_at: now,
            candidate: None,
            stable: 0,
            gate: HintGate::Hidden,
        }
    }

    /// What the last command did with its hint.
    pub fn gate(&self) -> HintGate {
        self.gate
    }
    pub fn command(
        &mut self,
        hint: PageHintState,
        now: Instant,
        width: u16,
        height: u16,
    ) -> [u8; 16] {
        let fresh = hint.update_seq != self.sequence;
        if fresh {
            self.sequence = hint.update_seq;
            self.changed_at = now;
        }
        let region = if hint.visible
            && !hint.focus_ambiguous
            && hint.region_kind == HintRegionKind::Video
            && now.saturating_duration_since(self.changed_at) < HINT_FRESHNESS
        {
            hint.video_region.and_then(|r| {
                // Keep odd edges lossless; never stretch the video to a tile grid.
                let x = r.x.checked_add(1)? & !1;
                let y = r.y.checked_add(1)? & !1;
                let right = r.x.checked_add(r.w)?.min(width as u32) & !1;
                let bottom = r.y.checked_add(r.h)?.min(height as u32) & !1;
                let w = right.checked_sub(x)?;
                let h = bottom.checked_sub(y)?;
                (w >= 64 && h >= 64).then_some([x as u16, y as u16, w as u16, h as u16])
            })
        } else {
            None
        };
        if region != self.candidate {
            self.candidate = region;
            self.stable = u8::from(fresh);
        } else if fresh {
            self.stable = self.stable.saturating_add(1);
        }
        let rect = region.filter(|_| self.stable >= 2).unwrap_or([0; 4]);
        self.gate = if !hint.visible {
            HintGate::Hidden
        } else if hint.focus_ambiguous {
            HintGate::Ambiguous
        } else if hint.region_kind != HintRegionKind::Video || hint.video_region.is_none() {
            HintGate::NoVideo
        } else if now.saturating_duration_since(self.changed_at) >= HINT_FRESHNESS {
            HintGate::Stale
        } else if region.is_none() {
            HintGate::Small
        } else if self.stable < 2 {
            HintGate::Unstable
        } else {
            HintGate::Sent
        };
        let mut bytes = [0; 16];
        bytes[0] = 0x10;
        bytes[1] = 1;
        for (i, value) in rect.into_iter().chain([width, height]).enumerate() {
            bytes[2 + 2 * i..4 + 2 * i].copy_from_slice(&value.to_le_bytes());
        }
        bytes
    }
}

/// Shared by the GPU tail's two directions: the frame size the worker last
/// reported, and, with BPANE_VIDEO_STATS=1, what became of the video hints
/// and how much encoded video the worker wrote.
#[derive(Debug, Default)]
pub struct TailVideo {
    enabled: bool,
    /// `width << 16 | height` of the worker's last grid; 0 before one.
    screen: AtomicU32,
    gates: [AtomicU32; HintGate::ALL.len()],
    access_units: AtomicU32,
    bytes: AtomicU64,
}

impl TailVideo {
    /// Counting is enabled by `BPANE_VIDEO_STATS=1`; any other value leaves it off.
    pub fn from_env() -> Self {
        Self::new(std::env::var("BPANE_VIDEO_STATS").as_deref() == Ok("1"))
    }

    pub fn new(enabled: bool) -> Self {
        Self {
            enabled,
            ..Self::default()
        }
    }

    pub fn set_screen(&self, width: u16, height: u16) {
        let packed = u32::from(width) << 16 | u32::from(height);
        self.screen.store(packed, Ordering::Relaxed);
    }

    /// The size of the frames the worker captures, once it sent a grid. The
    /// worker uses a video hint only when the hint names this size.
    pub fn screen(&self) -> Option<(u16, u16)> {
        let packed = self.screen.load(Ordering::Relaxed);
        (packed != 0).then_some(((packed >> 16) as u16, packed as u16))
    }

    pub fn count_gate(&self, gate: HintGate) {
        if self.enabled {
            self.gates[gate as usize].fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn count_access_unit(&self, bytes: usize) {
        if self.enabled {
            self.access_units.fetch_add(1, Ordering::Relaxed);
            self.bytes.fetch_add(bytes as u64, Ordering::Relaxed);
        }
    }

    /// The counters since the last line, which restart at zero; `None`
    /// unless enabled. `size` is the frame size the hints named last.
    pub fn report(&self, size: (u16, u16)) -> Option<String> {
        if !self.enabled {
            return None;
        }
        let counts = self
            .gates
            .each_ref()
            .map(|gate| gate.swap(0, Ordering::Relaxed));
        let ticks: u32 = counts.iter().sum();
        let mut line = format!("GPU video hints: ticks={ticks}");
        for (gate, count) in HintGate::ALL.iter().zip(counts) {
            line.push_str(&format!(" {}={count}", gate.name()));
        }
        let from = if self.screen().is_some() {
            "worker"
        } else {
            "request"
        };
        line.push_str(&format!(
            " size={}x{} sizeFrom={from} accessUnits={} bytes={}",
            size.0,
            size.1,
            self.access_units.swap(0, Ordering::Relaxed),
            self.bytes.swap(0, Ordering::Relaxed)
        ));
        Some(line)
    }
}

pub struct EncodedVideo<'a> {
    pub tile: VideoTileInfo,
    pub pts: u64,
    pub nals: Vec<&'a [u8]>,
}
impl<'a> EncodedVideo<'a> {
    pub fn parse(bytes: &'a [u8]) -> anyhow::Result<Self> {
        ensure!((29..=1_048_600).contains(&bytes.len()), "GPU video size");
        ensure!(
            bytes[0] == 2 && bytes[1] == 0 && bytes[22..24] == [0, 0],
            "GPU video version/reserved"
        );
        let mut r = [0u16; 6];
        for (i, value) in r.iter_mut().enumerate() {
            *value = u16::from_le_bytes(bytes[2 + 2 * i..4 + 2 * i].try_into()?);
        }
        ensure!(
            r[2] >= 64
                && r[3] >= 64
                && r[4] <= 1920
                && r[5] <= 1080
                && r[0] as u32 + r[2] as u32 <= r[4] as u32
                && r[1] as u32 + r[3] as u32 <= r[5] as u32
                && r[..4].iter().all(|v| v % 2 == 0),
            "GPU video rectangle"
        );
        let data = &bytes[24..];
        let mut starts = Vec::new();
        let mut at = 0;
        while at + 3 <= data.len() {
            let length = if data[at..].starts_with(&[0, 0, 0, 1]) {
                4
            } else if data[at..].starts_with(&[0, 0, 1]) {
                3
            } else {
                at += 1;
                continue;
            };
            ensure!(
                starts.len() < 128 && at + length < data.len(),
                "GPU video NAL bound"
            );
            starts.push((at, length));
            at += length;
        }
        ensure!(
            starts.first().is_some_and(|s| s.0 == 0),
            "GPU video Annex B prefix"
        );
        let mut nals = Vec::with_capacity(starts.len());
        for (i, &(start, prefix)) in starts.iter().enumerate() {
            let end = starts.get(i + 1).map_or(data.len(), |s| s.0);
            ensure!(
                end > start + prefix && data[start + prefix] & 0x80 == 0,
                "GPU video NAL header"
            );
            nals.push(&data[start..end]);
        }
        Ok(Self {
            tile: VideoTileInfo {
                tile_x: r[0],
                tile_y: r[1],
                tile_w: r[2],
                tile_h: r[3],
                screen_w: r[4],
                screen_h: r[5],
            },
            pts: u64::from_le_bytes(bytes[14..22].try_into()?),
            nals,
        })
    }
    pub async fn forward(
        &self,
        id: &mut u32,
        output: &tokio::sync::mpsc::Sender<Frame>,
    ) -> anyhow::Result<()> {
        for nal in &self.nals {
            let prefix = if nal.starts_with(&[0, 0, 0, 1]) { 4 } else { 3 };
            let kind = nal[prefix] & 31;
            // SPS/PPS must use the existing reliable keyframe transport too.
            if !matches!(kind, 1 | 5 | 6 | 7 | 8) {
                continue;
            }
            *id = id.checked_add(1).context("GPU video sequence exhausted")?;
            for frag in VideoDatagram::fragment_with_tile(
                *id,
                matches!(kind, 5 | 7 | 8),
                self.pts,
                nal,
                crate::video_datagram_max_fragment_size(Some(self.tile)),
                Some(self.tile),
            ) {
                tokio::time::timeout(
                    Duration::from_secs(5),
                    output.send(Frame::new(ChannelId::Video, frag.encode())),
                )
                .await??;
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "gpu_video_tests.rs"]
mod tests;
