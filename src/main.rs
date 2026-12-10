mod app;
mod capture;
mod report;
mod storage;
#[cfg(test)]
mod testutil;
mod timelapse;

fn main() -> eframe::Result {
    app::run()
}
