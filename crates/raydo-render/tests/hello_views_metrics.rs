//! Compare Raydo text metrics against the real Android 34 emulator UI dump for
//! the hello-views fixture.
//!
//! Reference bounds come from
//! `fixtures/reference/hello-views/art-api34-x86_64/ui_initial.xml`
//! (1080x2400 @ 420dpi). The TextView is wrap_content, so its bounds width is
//! the advance width of the string and its height is `descent - ascent` plus
//! font padding. We render the same strings with the real Roboto font and
//! report the pixel deltas.

use std::path::PathBuf;

use raydo_render::RenderContext;

fn reference_xml() -> Option<PathBuf> {
    let rel = "fixtures/reference/hello-views/art-api34-x86_64/ui_initial.xml";
    // Hard-fail under RAYDO_REQUIRE_FIXTURES; otherwise a loud skip.
    if !raydo_test_support::have_fixture(rel) {
        return None;
    }
    Some(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../")
            .join(rel),
    )
}

/// Find bounds for a node with the given resource-id in the single-line UI dump.
fn bounds_for(xml: &str, id: &str) -> Option<[i32; 4]> {
    let marker = format!("resource-id=\"{id}\"");
    let idx = xml.find(&marker)?;
    // `bounds` is near the end of the node; search the next `bounds="` after it.
    let rest = &xml[idx..];
    let b = rest.find("bounds=\"")?;
    let after = &rest[b + 8..];
    let end = after.find('"')?;
    let raw = &after[..end];
    // raw like "[42,317][231,368]": scan all signed integers.
    let mut nums = Vec::new();
    let mut cur = String::new();
    for ch in raw.chars() {
        if ch == '-' || ch.is_ascii_digit() {
            cur.push(ch);
        } else if !cur.is_empty() {
            if let Ok(v) = cur.parse::<i32>() {
                nums.push(v);
            }
            cur.clear();
        }
    }
    if !cur.is_empty() {
        if let Ok(v) = cur.parse::<i32>() {
            nums.push(v);
        }
    }
    if nums.len() >= 4 {
        Some([nums[0], nums[1], nums[2], nums[3]])
    } else {
        None
    }
}

#[test]
fn hello_views_text_metrics_vs_art() {
    let Some(xml_path) = raydo_test_support::require_some(reference_xml(), "hello_views_text_metrics_vs_art", "no hello-views reference UI dump at fixtures/reference") else {
        return;
    };
    let xml = std::fs::read_to_string(&xml_path).unwrap();
    let title = bounds_for(&xml, "dev.acos.fixtures.helloviews:id/title").unwrap();
    let result = bounds_for(&xml, "dev.acos.fixtures.helloviews:id/result").unwrap();
    let ref_title_w = title[2] - title[0];
    let ref_title_h = title[3] - title[1];
    let ref_result_w = result[2] - result[0];
    eprintln!(
        "ART reference title={:?} ({}x{}), result={:?} ({}x{})",
        title, ref_title_w, ref_title_h, result, ref_result_w, ref_title_h
    );

    let mut ctx = RenderContext::new();
    if raydo_test_support::require_prereq(ctx.has_fonts(), "hello_views_text_metrics_vs_art", "no fonts available (set RAYDO_FONT_DIR)").is_none() {
        return;
    }
    // The DeviceDefault TextView default size is 14sp, which the framework
    // resolves with `getDimensionPixelSize` (round to the nearest px): at
    // density 2.625 that is 37 px, not 36.75 px.
    let density = 2.625f32;
    let text_size = (14.0 * density).round();
    let paint = ctx.paint_create();
    ctx.paint_set_text_size(paint, text_size).unwrap();
    let typeface = ctx.typeface_create(None, 400, false).unwrap();
    ctx.paint_set_typeface(paint, typeface).unwrap();

    let title_text: Vec<u16> = "Hello Raydo".encode_utf16().collect();
    let result_text: Vec<u16> = "clicks: 0".encode_utf16().collect();
    let w_title = ctx.paint_measure_text(paint, &title_text).unwrap();
    let w_result = ctx.paint_measure_text(paint, &result_text).unwrap();
    let metrics = ctx.paint_get_font_metrics(paint).unwrap();
    // A `wrap_content` TextView with the default `includeFontPadding` takes its
    // height from `Paint.FontMetricsInt`, not the ascent/descent span:
    // `bottom.ceil() - top.floor()`.
    let h_text = metrics.bottom.ceil() - metrics.top.floor();

    let dw_title = (w_title - ref_title_w as f32).abs() / ref_title_w as f32 * 100.0;
    let dw_result = (w_result - ref_result_w as f32).abs() / ref_result_w as f32 * 100.0;
    let dh = (h_text - ref_title_h as f32).abs() / ref_title_h as f32 * 100.0;
    eprintln!(
        "Raydo text metrics @{text_size}px: title={:.2}px (ref {}px, delta {:.1}%), result={:.2}px (ref {}px, delta {:.1}%), wrap height={:.0}px (ref {}px, delta {:.1}%)",
        w_title, ref_title_w, dw_title, w_result, ref_result_w, dw_result, h_text, ref_title_h, dh
    );
    eprintln!(
        "font metrics: top={:.2} ascent={:.2} descent={:.2} bottom={:.2} leading={:.2}",
        metrics.top, metrics.ascent, metrics.descent, metrics.bottom, metrics.leading
    );

    // The real emulator image and the host font may differ slightly; assert a
    // bounded fidelity rather than pixel-exact equality.
    assert!(dw_title < 20.0, "title width delta {dw_title:.1}%");
    assert!(dw_result < 20.0, "result width delta {dw_result:.1}%");
    // W185-A: the Skia `top`/`bottom` metrics now reproduce the ART
    // `wrap_content` TextView height (51 px) within the 2 px acceptance bound.
    assert!(
        (h_text - ref_title_h as f32).abs() <= 2.0,
        "wrap height {h_text} vs reference {ref_title_h}"
    );
}
