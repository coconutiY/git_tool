mod app;
mod theme;
mod graph;
mod git;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: eframe::egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 720.0])
            .with_title("Git Tool"),
        ..Default::default()
    };
    eframe::run_native(
        "Git Tool",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(cc)))),
    )
}
