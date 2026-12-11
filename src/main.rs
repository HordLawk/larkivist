mod activity_log;
mod app;
mod capture;
mod idle;
mod report;
mod storage;
#[cfg(test)]
mod testutil;
mod timelapse;
mod tracker;

fn main() -> eframe::Result {
    app::run()
}
