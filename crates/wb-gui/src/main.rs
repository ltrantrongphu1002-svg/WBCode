#[cfg(feature = "desktop")]
fn main() {
    wb_gui::run();
}

#[cfg(not(feature = "desktop"))]
fn main() {
    eprintln!("WB Studio desktop requires: cargo run -p wb-gui --features desktop");
}
