#![cfg_attr(windows, windows_subsystem = "windows")]

fn main() {
    muxflow_gpui::perf::start_clock();
    muxflow_gpui::app::run();
}
