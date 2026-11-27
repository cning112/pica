#![allow(deprecated)] // stable area ids use Id::new

//! Isolates the egui overlay: it must produce drawable geometry without a GPU.
//!
//! egui 0.37 performs a sizing pass the first time an `Area` is shown (it emits
//! `Shape::Noop`), so integrations must render a second frame before expecting
//! visible UI. Pica explicitly requests that extra frame.

use egui::{Color32, Context, Id, Pos2, RawInput, Rect, Vec2};

fn input(width: f32, height: f32) -> RawInput {
    RawInput {
        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(width, height))),
        ..Default::default()
    }
}

#[test]
fn a_simple_overlay_tessellates_on_the_second_pass() {
    let ctx = Context::default();

    let mut first = ctx.run_pass(input(1280.0, 860.0), |ctx| {
        egui::Area::new(Id::new("test-area"))
            .fixed_pos(Pos2::ZERO)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::from_rgb(40, 40, 40))
                    .inner_margin(8)
                    .show(ui, |ui| {
                        ui.label("hello");
                        let _ = ui.button("ok");
                    });
            });
    });
    first.textures_delta.clear();
    let first_jobs = ctx.tessellate(first.shapes, first.pixels_per_point);
    assert!(first_jobs.is_empty(), "first pass is a sizing pass");

    let mut second = ctx.run_pass(input(1280.0, 860.0), |ctx| {
        egui::Area::new(Id::new("test-area"))
            .fixed_pos(Pos2::ZERO)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(Color32::from_rgb(40, 40, 40))
                    .inner_margin(8)
                    .show(ui, |ui| {
                        ui.label("hello");
                        let _ = ui.button("ok");
                    });
            });
    });
    let jobs = ctx.tessellate(second.shapes, second.pixels_per_point);
    second.textures_delta.clear();
    assert!(!jobs.is_empty(), "second pass must produce primitives");
}

#[test]
fn a_top_level_label_tessellates() {
    let ctx = Context::default();
    let draw = |ctx: &Context| {
        egui::Area::new(Id::new("top"))
            .fixed_pos(Pos2::ZERO)
            .show(ctx, |ui| {
                ui.label("hello world");
            });
    };

    let mut first = ctx.run_pass(input(800.0, 600.0), |ctx| draw(ctx));
    first.textures_delta.clear();
    let _ = ctx.tessellate(first.shapes, first.pixels_per_point);

    let mut second = ctx.run_pass(input(800.0, 600.0), |ctx| draw(ctx));
    let jobs = ctx.tessellate(second.shapes, second.pixels_per_point);
    second.textures_delta.clear();
    assert!(!jobs.is_empty(), "second pass produced no primitives");
}
