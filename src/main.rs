#![cfg_attr(all(not(debug_assertions), windows), windows_subsystem = "windows")]

mod app;
mod cleanup;
mod danger;
mod history;
mod rules;
mod scanner;
mod updater;
mod util;

fn main() -> eframe::Result {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(|s| s.as_str()) == Some("--cli") {
        let roots: Vec<_> = args[1..].iter().map(std::path::PathBuf::from).collect();
        let progress = scanner::Progress::default();
        let res = scanner::scan(&roots, &progress);
        println!("scanned {} files, {} in {:.1?}", res.total_files, util::fmt_size(res.total_bytes), res.elapsed);
        for f in res.findings.iter().take(40) {
            println!("{:>10}  danger {:>3}  [{}] {}", util::fmt_size(f.size), f.danger, f.rule_name, f.path.display());
        }
        println!("-- large files --");
        for f in res.files.iter().take(10) {
            println!("{:>10}  danger {:>3}  {}", util::fmt_size(f.size), f.danger, f.path.display());
        }
        return Ok(());
    }
    if args.first().map(|s| s.as_str()) == Some("--version") {
        println!("wastehunter {}", updater::CURRENT);
        return Ok(());
    }
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1100.0, 700.0])
            .with_min_inner_size([760.0, 480.0])
            .with_title("WasteHunter"),
        ..Default::default()
    };
    eframe::run_native(
        "WasteHunter",
        options,
        Box::new(|cc| Ok(Box::new(app::App::new(&cc.egui_ctx)))),
    )
}
