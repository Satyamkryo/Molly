// Prevents additional console window on Windows in release, debug builds keep
// stdout so `M0_MEASURE` spike measurement lines stay visible.
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    molly_lib::run();
}
