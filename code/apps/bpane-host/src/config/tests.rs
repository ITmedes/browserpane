use super::*;
use std::ffi::OsString;
use std::sync::{Mutex, MutexGuard};

static ENVIRONMENT_LOCK: Mutex<()> = Mutex::new(());

struct EnvironmentFixture {
    _lock: MutexGuard<'static, ()>,
    original_values: Vec<(&'static str, Option<OsString>)>,
}

impl EnvironmentFixture {
    fn capture(names: &[&'static str]) -> Self {
        let lock = ENVIRONMENT_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let original_values = names
            .iter()
            .map(|name| (*name, std::env::var_os(name)))
            .collect();
        Self {
            _lock: lock,
            original_values,
        }
    }
}

impl Drop for EnvironmentFixture {
    fn drop(&mut self) {
        for (name, value) in self.original_values.drain(..) {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

#[test]
fn h264_mode_defaults_to_video_tiles() {
    let _environment = EnvironmentFixture::capture(&["BPANE_H264_MODE"]);
    // With no env var set, from_env() should return VideoTiles.
    std::env::remove_var("BPANE_H264_MODE");
    assert_eq!(H264Mode::from_env(), H264Mode::VideoTiles);
}

#[test]
fn h264_mode_invalid_value_uses_the_default_not_always() {
    let _environment = EnvironmentFixture::capture(&["BPANE_H264_MODE"]);
    for value in ["video_tile", "auto", "1", "alway s"] {
        std::env::set_var("BPANE_H264_MODE", value);
        assert_eq!(H264Mode::from_env(), H264Mode::VideoTiles, "{value}");
    }
    // Explicit values keep their meaning.
    std::env::set_var("BPANE_H264_MODE", " Always ");
    assert_eq!(H264Mode::from_env(), H264Mode::Always);
    std::env::set_var("BPANE_H264_MODE", "off");
    assert_eq!(H264Mode::from_env(), H264Mode::Off);
}

#[test]
fn h264_mode_always_starts_enabled() {
    assert!(H264Mode::Always.starts_enabled());
}

#[test]
fn h264_mode_video_tiles_does_not_start_enabled() {
    assert!(!H264Mode::VideoTiles.starts_enabled());
}

#[test]
fn h264_mode_off_does_not_start_enabled() {
    assert!(!H264Mode::Off.starts_enabled());
}

#[test]
fn tile_size_default_is_64() {
    let _environment = EnvironmentFixture::capture(&["BPANE_TILE_SIZE"]);
    std::env::remove_var("BPANE_TILE_SIZE");
    assert_eq!(tile_size_from_env(), 64);
}

#[test]
fn tile_size_clamps_below_minimum() {
    let _environment = EnvironmentFixture::capture(&["BPANE_TILE_SIZE"]);
    std::env::set_var("BPANE_TILE_SIZE", "8");
    let size = tile_size_from_env();
    assert!(size >= 32, "tile size {size} should be >= 32");
    std::env::remove_var("BPANE_TILE_SIZE");
}

#[test]
fn tile_size_aligns_to_16() {
    let _environment = EnvironmentFixture::capture(&["BPANE_TILE_SIZE"]);
    std::env::set_var("BPANE_TILE_SIZE", "100");
    let size = tile_size_from_env();
    assert_eq!(size % 16, 0, "tile size {size} should be 16-aligned");
    assert_eq!(size, 96);
    std::env::remove_var("BPANE_TILE_SIZE");
}

#[test]
fn env_bool_parses_true_variants() {
    let _environment = EnvironmentFixture::capture(&["_TEST_BOOL_TRUE"]);
    for val in &["1", "true", "yes", "on", "TRUE", "Yes", "ON"] {
        std::env::set_var("_TEST_BOOL_TRUE", val);
        assert!(env_bool("_TEST_BOOL_TRUE", false), "failed for {val}");
    }
    std::env::remove_var("_TEST_BOOL_TRUE");
}

#[test]
fn env_bool_parses_false_variants() {
    let _environment = EnvironmentFixture::capture(&["_TEST_BOOL_FALSE"]);
    for val in &["0", "false", "no", "off", "FALSE", "No", "OFF"] {
        std::env::set_var("_TEST_BOOL_FALSE", val);
        assert!(!env_bool("_TEST_BOOL_FALSE", true), "failed for {val}");
    }
    std::env::remove_var("_TEST_BOOL_FALSE");
}

#[test]
fn env_bool_returns_default_when_unset() {
    let _environment = EnvironmentFixture::capture(&["_TEST_BOOL_UNSET"]);
    std::env::remove_var("_TEST_BOOL_UNSET");
    assert!(env_bool("_TEST_BOOL_UNSET", true));
    assert!(!env_bool("_TEST_BOOL_UNSET", false));
}

#[test]
fn env_u16_clamped_respects_bounds() {
    let _environment = EnvironmentFixture::capture(&["_TEST_U16"]);
    std::env::set_var("_TEST_U16", "999");
    assert_eq!(env_u16_clamped("_TEST_U16", 50, 10, 100), 100);
    std::env::set_var("_TEST_U16", "5");
    assert_eq!(env_u16_clamped("_TEST_U16", 50, 10, 100), 10);
    std::env::set_var("_TEST_U16", "42");
    assert_eq!(env_u16_clamped("_TEST_U16", 50, 10, 100), 42);
    std::env::remove_var("_TEST_U16");
}

#[test]
fn env_f32_clamped_rejects_nan() {
    let _environment = EnvironmentFixture::capture(&["_TEST_F32"]);
    std::env::set_var("_TEST_F32", "NaN");
    assert_eq!(env_f32_clamped("_TEST_F32", 0.5, 0.0, 1.0), 0.5);
    std::env::remove_var("_TEST_F32");
}

#[test]
fn tile_capture_config_has_sane_defaults() {
    let _environment = EnvironmentFixture::capture(&[
        "BPANE_H264_MODE",
        "BPANE_TILE_SIZE",
        "BPANE_TILE_CODEC",
        "BPANE_CHROMIUM_WHEEL_STEP_PX",
        "BPANE_SCROLL_COPY_QUANTUM_PX",
        "BPANE_SCROLL_ACTIVE_FRAME_INTERVAL_MS",
        "BPANE_SCROLL_ACTIVE_CAPTURE_FRAMES",
        "BPANE_TILE_FRAME_INTERVAL_MS",
        "BPANE_CDP_MIN_VIDEO_WIDTH",
        "BPANE_CDP_MIN_VIDEO_HEIGHT",
        "BPANE_CDP_MIN_VIDEO_AREA_RATIO",
        "BPANE_CDP_VIDEO_TILE_MARGIN",
        "BPANE_SCROLL_THIN_MODE",
    ]);
    // Clear all env vars that could affect config.
    for var in &[
        "BPANE_H264_MODE",
        "BPANE_TILE_SIZE",
        "BPANE_TILE_CODEC",
        "BPANE_CHROMIUM_WHEEL_STEP_PX",
        "BPANE_SCROLL_COPY_QUANTUM_PX",
        "BPANE_SCROLL_ACTIVE_FRAME_INTERVAL_MS",
        "BPANE_SCROLL_ACTIVE_CAPTURE_FRAMES",
        "BPANE_TILE_FRAME_INTERVAL_MS",
        "BPANE_CDP_MIN_VIDEO_WIDTH",
        "BPANE_CDP_MIN_VIDEO_HEIGHT",
        "BPANE_CDP_MIN_VIDEO_AREA_RATIO",
        "BPANE_CDP_VIDEO_TILE_MARGIN",
        "BPANE_SCROLL_THIN_MODE",
    ] {
        std::env::remove_var(var);
    }

    let cfg = TileCaptureConfig::from_env();
    assert_eq!(cfg.h264_mode, H264Mode::VideoTiles);
    assert_eq!(cfg.tile_size, 64);
    assert_eq!(cfg.chromium_wheel_step_px, 64);
    assert_eq!(cfg.scroll_copy_quantum_px, 32);
    assert_eq!(cfg.base_frame_interval, Duration::from_millis(16));
    assert!(cfg.video_classification_enabled);
    assert!(!cfg.scroll_thin_mode_enabled);
    assert!(cfg.min_cdp_video_width_px % 2 == 0, "width must be even");
    assert!(cfg.min_cdp_video_height_px % 2 == 0, "height must be even");
    assert_eq!(cfg.cdp_video_tile_margin, 1);
}

#[test]
fn tile_capture_interval_is_configurable_and_bounded() {
    let _environment = EnvironmentFixture::capture(&["BPANE_TILE_FRAME_INTERVAL_MS"]);
    for (value, expected_ms) in [("100", 100), ("0", 8), ("2000", 1000), ("invalid", 16)] {
        std::env::set_var("BPANE_TILE_FRAME_INTERVAL_MS", value);
        assert_eq!(
            TileCaptureConfig::from_env().base_frame_interval,
            Duration::from_millis(expected_ms)
        );
    }
}

#[test]
fn experimental_damage_readback_is_opt_in_and_invalid_values_stay_off() {
    let _environment = EnvironmentFixture::capture(&["BPANE_EXPERIMENTAL_DAMAGE_READBACK"]);
    std::env::remove_var("BPANE_EXPERIMENTAL_DAMAGE_READBACK");
    assert!(!TileCaptureConfig::from_env().damage_readback);
    for (value, enabled) in [("1", true), ("0", false), ("invalid", false)] {
        std::env::set_var("BPANE_EXPERIMENTAL_DAMAGE_READBACK", value);
        assert_eq!(TileCaptureConfig::from_env().damage_readback, enabled);
    }
}

#[test]
fn scroll_copy_quantum_defaults_to_half_tile_without_changing_wheel_input() {
    let _environment = EnvironmentFixture::capture(&[
        "BPANE_SCROLL_COPY_QUANTUM_PX",
        "BPANE_CHROMIUM_WHEEL_STEP_PX",
    ]);
    std::env::remove_var("BPANE_SCROLL_COPY_QUANTUM_PX");
    std::env::set_var("BPANE_CHROMIUM_WHEEL_STEP_PX", "128");
    let cfg = TileCaptureConfig::from_env();
    assert_eq!(cfg.scroll_copy_quantum_px, 32);
    assert_eq!(cfg.chromium_wheel_step_px, 128);
    for quantum in [0u16, 16, 64, 96, 512] {
        std::env::set_var("BPANE_SCROLL_COPY_QUANTUM_PX", quantum.to_string());
        let cfg = TileCaptureConfig::from_env();
        assert_eq!(cfg.scroll_copy_quantum_px, quantum);
        assert_eq!(cfg.chromium_wheel_step_px, 128);
    }
}

#[test]
fn experimental_damage_analysis_is_independently_opt_in() {
    let _environment = EnvironmentFixture::capture(&["BPANE_EXPERIMENTAL_DAMAGE_ANALYSIS"]);
    std::env::remove_var("BPANE_EXPERIMENTAL_DAMAGE_ANALYSIS");
    assert!(!TileCaptureConfig::from_env().damage_analysis);
    for (value, enabled) in [("1", true), ("0", false), ("invalid", false)] {
        std::env::set_var("BPANE_EXPERIMENTAL_DAMAGE_ANALYSIS", value);
        assert_eq!(TileCaptureConfig::from_env().damage_analysis, enabled);
    }
}

#[test]
fn tile_capture_config_off_disables_classification() {
    let _environment = EnvironmentFixture::capture(&["BPANE_H264_MODE"]);
    std::env::set_var("BPANE_H264_MODE", "off");
    let cfg = TileCaptureConfig::from_env();
    assert_eq!(cfg.h264_mode, H264Mode::Off);
    assert!(!cfg.video_classification_enabled);
    std::env::remove_var("BPANE_H264_MODE");
}

#[test]
fn tile_codec_defaults_to_qoi() {
    let _environment = EnvironmentFixture::capture(&["BPANE_TILE_CODEC"]);
    std::env::remove_var("BPANE_TILE_CODEC");
    assert_eq!(tile_codec_from_env(), TileCodec::Qoi);
}

#[test]
fn tile_codec_parses_zstd() {
    let _environment = EnvironmentFixture::capture(&["BPANE_TILE_CODEC"]);
    std::env::set_var("BPANE_TILE_CODEC", "zstd");
    assert_eq!(tile_codec_from_env(), TileCodec::Zstd);
    std::env::remove_var("BPANE_TILE_CODEC");
}

#[test]
fn tile_codec_unknown_falls_back_to_qoi() {
    let _environment = EnvironmentFixture::capture(&["BPANE_TILE_CODEC"]);
    std::env::set_var("BPANE_TILE_CODEC", "jpeg");
    assert_eq!(tile_codec_from_env(), TileCodec::Qoi);
    std::env::remove_var("BPANE_TILE_CODEC");
}

#[test]
fn video_tile_margin_clamps_to_supported_range() {
    let _environment = EnvironmentFixture::capture(&["BPANE_CDP_VIDEO_TILE_MARGIN"]);
    std::env::set_var("BPANE_CDP_VIDEO_TILE_MARGIN", "9");
    let cfg = TileCaptureConfig::from_env();
    assert_eq!(cfg.cdp_video_tile_margin, 3);
    std::env::remove_var("BPANE_CDP_VIDEO_TILE_MARGIN");
}

#[test]
fn env_u32_clamped_respects_bounds() {
    let _environment = EnvironmentFixture::capture(&["_TEST_U32"]);
    std::env::set_var("_TEST_U32", "99999");
    assert_eq!(env_u32_clamped("_TEST_U32", 500, 100, 1000), 1000);
    std::env::set_var("_TEST_U32", "50");
    assert_eq!(env_u32_clamped("_TEST_U32", 500, 100, 1000), 100);
    std::env::set_var("_TEST_U32", "750");
    assert_eq!(env_u32_clamped("_TEST_U32", 500, 100, 1000), 750);
    std::env::remove_var("_TEST_U32");
}

#[test]
fn env_u32_clamped_returns_default_when_unset() {
    let _environment = EnvironmentFixture::capture(&["_TEST_U32_UNSET"]);
    std::env::remove_var("_TEST_U32_UNSET");
    assert_eq!(env_u32_clamped("_TEST_U32_UNSET", 500, 100, 1000), 500);
}

#[test]
fn env_u32_clamped_returns_default_on_invalid() {
    let _environment = EnvironmentFixture::capture(&["_TEST_U32_BAD"]);
    std::env::set_var("_TEST_U32_BAD", "not_a_number");
    assert_eq!(env_u32_clamped("_TEST_U32_BAD", 500, 100, 1000), 500);
    std::env::remove_var("_TEST_U32_BAD");
}

#[test]
fn preflight_checks_does_not_panic() {
    // Just verify it doesn't crash — it only logs warnings.
    preflight_checks();
}

#[test]
fn tile_group_is_off_unless_exactly_zstd_or_zstd_all() {
    assert_eq!(tile_group_from(None), TileGroup::Off);
    assert_eq!(tile_group_from(Some("")), TileGroup::Off);
    assert_eq!(tile_group_from(Some("off")), TileGroup::Off);
    assert_eq!(tile_group_from(Some("zstd")), TileGroup::Zstd);
    assert_eq!(tile_group_from(Some(" zstd ")), TileGroup::Zstd);
    assert_eq!(tile_group_from(Some("zstd-all")), TileGroup::ZstdAll);
    assert_eq!(tile_group_from(Some("ZSTD1")), TileGroup::Off);
    assert_eq!(tile_group_from(Some("zstd_all")), TileGroup::Off);
    assert_eq!(tile_group_from(Some("all")), TileGroup::Off);
    assert_eq!(tile_group_from(Some("lz4")), TileGroup::Off);
    assert!(!TileGroup::Off.on() && TileGroup::Zstd.on() && TileGroup::ZstdAll.on());
}
