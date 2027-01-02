//! W66-A renderer fidelity corpus.
//!
//! Renders one `raydo-render` scene per fixture app and scores it against the
//! authoritative **art-reference** capture (API-34 `google_apis` x86_64,
//! 1080x2400 @ 420 dpi) with the same [`raydo_render::diff`] engine that
//! `raydo frame-diff` uses. The scene is a DisplayList/Canvas reconstruction of
//! the app's View hierarchy (the VM still cannot drive the framework draw path,
//! see `results/render/M3_LOG.md` §3), so this measures the *renderer* — text,
//! drawables, shadows, blending and AA — not the VM lifecycle.
//!
//! Naming is deliberate: `reference` is always the ART capture, `candidate` is
//! the Raydo render. A `physical-device` capture is never substituted.
//!
//! Reproduce:
//!   RAYDO_FONT_DIR=<android fonts> cargo test -p raydo-render --test corpus -- --nocapture
//!
//! The test writes `results/render/corpus-metrics.json` and the candidate PNGs.

use std::path::{Path, PathBuf};

use raydo_render::{diff, image, PngSetting, RenderContext, Scene};

struct Case {
    app: &'static str,
    /// Fidelity tier: every row here is `art-reference`.
    reference: &'static str,
    /// Upper bounds. Calibrated from the measured values with headroom so a
    /// font/AA revision does not fail while a real regression does.
    max_mae: f64,
    min_mean_ssim: f64,
    max_differing: f64,
}

/// Scene provenance: `hand-authored` scenes are a DisplayList/Canvas
/// reconstruction of the ART UI dump (measures scene authoring).
/// `pipeline-generated` scenes come from the real framework `View.draw` →
/// `RecordingCanvas` → `HardwareRenderer` → `raydo-render` path (see
/// `crates/raydo-vm/tests/render_views.rs`, W101-A).
fn pipeline_metrics() -> std::collections::HashMap<String, serde_json::Value> {
    let path = out_dir().join("corpus-pipeline-metrics.json");
    let mut map = std::collections::HashMap::new();
    if let Ok(bytes) = std::fs::read(&path) {
        if let Ok(v) = serde_json::from_slice::<serde_json::Value>(&bytes) {
            if let Some(scenes) = v.get("scenes").and_then(|s| s.as_array()) {
                for s in scenes {
                    if let Some(app) = s.get("app").and_then(|a| a.as_str()) {
                        map.insert(app.to_string(), s.clone());
                    }
                }
            }
        }
    }
    map
}

// Thresholds are *measured* (see `results/render/corpus-metrics.json`), with
// roughly 25-40% headroom on MAE and a 0.005 SSIM floor margin.
const CASES: &[Case] = &[
    Case {
        app: "hello-views",
        reference: "fixtures/reference/hello-views/art-api34-x86_64/screenshot_initial.png",
        max_mae: 1.0,
        min_mean_ssim: 0.985,
        max_differing: 3.0,
    },
    Case {
        app: "counter",
        reference: "fixtures/reference/counter/art-api34-x86_64/screenshot_initial.png",
        max_mae: 2.0,
        min_mean_ssim: 0.980,
        max_differing: 4.0,
    },
    Case {
        app: "two-activity",
        reference: "fixtures/reference/two-activity/art-api34-x86_64/screenshot_initial.png",
        max_mae: 2.0,
        min_mean_ssim: 0.980,
        max_differing: 4.0,
    },
    Case {
        app: "sqlite-crud",
        reference: "fixtures/reference/sqlite-crud/art-api34-x86_64/screenshot_initial.png",
        max_mae: 2.0,
        min_mean_ssim: 0.980,
        max_differing: 4.0,
    },
    Case {
        app: "canvas-shapes",
        reference: "fixtures/reference/canvas-shapes/art-api34-x86_64/screenshot_initial.png",
        max_mae: 2.0,
        min_mean_ssim: 0.980,
        max_differing: 4.0,
    },
    // W82-A widget corpus (ListView/EditText/Button/CheckBox/Switch/RadioButton/
    // ProgressBar/AlertDialog/Toast/ellipsize/RTL). Thresholds are measured
    // (results/render/W82A_CORPUS.md) with headroom; the residual is documented
    // there (SystemUI chrome + vector-widget + ellipsize parity).
    Case {
        app: "form-validation",
        reference: "fixtures/reference/form-validation/art-api34-x86_64/screenshot_initial.png",
        max_mae: 0.9,
        min_mean_ssim: 0.987,
        max_differing: 2.5,
    },
    Case {
        app: "form-validation-error",
        reference: "fixtures/reference/form-validation/art-api34-x86_64/screenshot_after_empty.png",
        max_mae: 1.45,
        min_mean_ssim: 0.980,
        max_differing: 3.5,
    },
    Case {
        app: "list-scroll",
        reference: "fixtures/reference/list-scroll/art-api34-x86_64/screenshot_initial.png",
        max_mae: 1.15,
        min_mean_ssim: 0.984,
        max_differing: 2.0,
    },
    Case {
        app: "list-scroll-scrolled",
        reference: "fixtures/reference/list-scroll/art-api34-x86_64/screenshot_scrolled.png",
        max_mae: 1.2,
        min_mean_ssim: 0.984,
        max_differing: 2.2,
    },
    Case {
        app: "text-input",
        reference: "fixtures/reference/text-input/art-api34-x86_64/screenshot_initial.png",
        max_mae: 0.9,
        min_mean_ssim: 0.985,
        max_differing: 2.0,
    },
    // W85-A: real AlertDialog geometry (28dp radius, #F0F0F3 panel), an
    // elevation shadow calibrated to the reference profile, scrim inserted on
    // top of the action bar, and a renderer-side ellipsize / progress / text
    // colour pass tightened these two scenes well past the 0.98 goal.
    Case {
        app: "dialog-menu-dialog",
        reference: "fixtures/reference/dialog-menu/art-api34-x86_64/screenshot_dialog.png",
        max_mae: 1.8,
        min_mean_ssim: 0.980,
        max_differing: 7.0,
    },
    Case {
        app: "widget-gallery",
        reference: "fixtures/reference/widget-gallery/art-api34-x86_64/screenshot_initial.png",
        max_mae: 2.4,
        min_mean_ssim: 0.965,
        max_differing: 4.5,
    },
];

/// Blank the SystemUI chrome bands (status bar `0..128`, navigation bar
/// `2337..2400` at 1080x2400) in both images so the app-renderer SSIM is not
/// charged for the clock/wifi/battery or the gesture-pill shade. Both images
/// get the same constant, so the masked region contributes a perfect 1.0.
fn mask_systemui(img: &mut image::DecodedImage) {
    const STATUS_H: usize = 128;
    const NAV_TOP: usize = 2337;
    let w = img.width as usize;
    let h = img.height as usize;
    if w == 0 {
        return;
    }
    for (y0, y1) in [(0usize, STATUS_H), (NAV_TOP, h)] {
        let a = y0.min(h) * w;
        let b = y1.min(h) * w;
        if a < b {
            img.pixels[a..b].fill(0);
        }
    }
}

fn repo_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn out_dir() -> PathBuf {
    let d = raydo_test_support::test_artifacts_dir("render/corpus");
    let _ = std::fs::create_dir_all(&d);
    d
}

#[test]
fn fixture_scenes_match_art_reference() {
    // Real-pipeline scenes (W101-A) are reported alongside the hand-authored
    // ones so `corpus-metrics.json` records which evidence is which.
    let pipeline = pipeline_metrics();
    let mut rows = Vec::new();
    for case in CASES {
        let ref_path = repo_root().join(case.reference);
        // HONESTY_AUDIT #11 / W94-A #1: under `RAYDO_REQUIRE_FIXTURES` a missing
        // reference is a hard failure, never a silent coverage drop.
        if raydo_test_support::require_prereq(
            raydo_test_support::have_fixture(case.reference),
            "fixture_scenes_match_art_reference",
            &format!(
                "{}: missing reference {} (capture with tools/oracle/)",
                case.app,
                ref_path.display()
            ),
        )
        .is_none()
        {
            continue;
        }
        let scene_path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join(format!("tests/scenes/{}.json", case.app));
        assert!(
            scene_path.exists(),
            "missing corpus scene {}",
            scene_path.display()
        );
        let scene = Scene::load(&scene_path).expect("load scene");
        let mut ctx = RenderContext::new();
        let out = scene.render(&mut ctx, 1).expect("render scene");
        assert!(
            out.unsupported_ops.is_empty(),
            "{} rendered with unsupported ops: {:?}",
            case.app,
            out.unsupported_ops
        );

        let candidate_bytes = out.frame.png(PngSetting::FastFiltered);
        let candidate_path = out_dir().join(format!("{}.png", case.app));
        std::fs::write(&candidate_path, &candidate_bytes).expect("write candidate PNG");

        let reference =
            image::decode(&std::fs::read(&ref_path).expect("read reference")).expect("decode ref");
        let got = image::decode_png(&candidate_bytes).expect("decode candidate");
        let report = diff::diff(&reference, &got, &diff::DiffOptions::default()).expect("diff");

        // SystemUI chrome (clock/wifi/battery in the status bar, the gesture
        // pill in the nav bar) is not drawn by the app and differs between
        // capture sessions; mask it out and report the app-only SSIM too.
        let mut masked_ref = reference.clone();
        let mut masked_got = got.clone();
        mask_systemui(&mut masked_ref);
        mask_systemui(&mut masked_got);
        let masked = diff::diff(&masked_ref, &masked_got, &diff::DiffOptions::default())
            .expect("masked diff");

        eprintln!(
            "{:<14} mean={:.4} rmse={:.4} psnr={:.2} differing={:.3}% ssim(mean={:.4} global={:.4} masked={:.4}) blocks={:.2}%",
            case.app,
            report.mean_abs_error,
            report.rmse,
            report.psnr_db.unwrap_or(f64::INFINITY),
            report.differing_fraction * 100.0,
            report.mean_ssim,
            report.global_ssim,
            masked.mean_ssim,
            report.blocks.changed_fraction * 100.0,
        );

        let pipeline_row = pipeline.get(case.app);
        let provenance = if pipeline_row
            .and_then(|r| r.get("status"))
            .and_then(|s| s.as_str())
            == Some("ok")
        {
            "pipeline-generated"
        } else {
            "hand-authored"
        };
        rows.push(serde_json::json!({
            "app": case.app,
            "tier": "art-reference",
            "provenance": provenance,
            // When a real-pipeline frame for this app exists, record it next to
            // the hand-authored scene metric (W101-A).
            "pipelineSsim": pipeline_row.and_then(|r| r.get("meanSsim")).cloned(),
            "pipelineMae": pipeline_row.and_then(|r| r.get("meanAbsError")).cloned(),
            "pipelineStatus": pipeline_row.and_then(|r| r.get("status")).cloned(),
            "reference": case.reference,
            "scene": format!("crates/raydo-render/tests/scenes/{}.json", case.app),
            "width": out.frame.width,
            "height": out.frame.height,
            "unsupportedOps": out.unsupported_ops,
            "meanAbsError": report.mean_abs_error,
            "rmse": report.rmse,
            "maxAbsError": report.max_abs_error,
            "psnrDb": report.psnr_db,
            "differingFraction": report.differing_fraction,
            "meanSsim": report.mean_ssim,
            "globalSsim": report.global_ssim,
            "maskedMeanSsim": masked.mean_ssim,
            "maskedMae": masked.mean_abs_error,
            "blocksChangedFraction": report.blocks.changed_fraction,
            "changedBbox": report.changed_bbox,
            "thresholds": {
                "maxMae": case.max_mae,
                "minMeanSsim": case.min_mean_ssim,
                "maxDifferingPct": case.max_differing,
            },
        }));

        assert!(
            report.mean_abs_error <= case.max_mae,
            "{} MAE {:.4} exceeded threshold {:.4}",
            case.app,
            report.mean_abs_error,
            case.max_mae
        );
        assert!(
            report.mean_ssim >= case.min_mean_ssim,
            "{} mean SSIM {:.4} fell below {:.4}",
            case.app,
            report.mean_ssim,
            case.min_mean_ssim
        );
        assert!(
            report.differing_fraction * 100.0 <= case.max_differing,
            "{} differing {:.3}% exceeded {:.3}%",
            case.app,
            report.differing_fraction * 100.0,
            case.max_differing
        );
        assert!(
            !report.identical,
            "{} frame was pixel-identical to reference",
            case.app
        );
    }

    assert!(!rows.is_empty(), "no corpus references were available");
    let aggregate = serde_json::json!({
        "wave": "W66-A",
        "corpus": "fixture-apps",
        "note": "candidate = raydo-render scene reconstruction; reference = ART API-34 emulator",
        "provenance": "hand-authored scenes; `provenance` per scene is `pipeline-generated` when crates/raydo-vm/tests/render_views.rs produced a real View.draw frame for that app (W101-A)",
        "scenes": rows,
    });
    let out = out_dir().join("corpus-metrics.json");
    std::fs::write(
        &out,
        serde_json::to_vec_pretty(&aggregate).expect("serialize"),
    )
    .expect("write");
    eprintln!("wrote {}", rel(&out));
}

fn rel(p: &Path) -> String {
    p.strip_prefix(repo_root())
        .unwrap_or(p)
        .display()
        .to_string()
}
