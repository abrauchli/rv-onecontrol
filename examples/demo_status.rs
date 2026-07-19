//! Offline demo of the status renderer using the reference-capture values
//! plus a fuel tank at 22%. Run: cargo run --example demo_status
use rv_onecontrol::status::{Registry, Sample};

fn main() {
    let mut reg = Registry::default();
    reg.name(0x27, "Grey tank");
    reg.name(0x60, "Black tank 2");
    reg.name(0x46, "Fuel"); // discovered id, now at 22%
    reg.name(0x2a, "Fresh tank");

    let readings = vec![
        reg.resolve(0x2a, Sample::Byte(0)),     // fresh 0%
        reg.resolve(0x27, Sample::Byte(100)),   // grey full
        reg.resolve(0x60, Sample::Byte(100)),   // black2 full
        reg.resolve(0x46, Sample::Byte(22)),    // fuel 22%
        reg.resolve(0x7c, Sample::Volts(13.2)), // battery
        reg.resolve(0xd4, Sample::Byte(0)),     // pump off
        reg.resolve(0x4d, Sample::Byte(1)),     // heater on
        reg.resolve(0x67, Sample::Byte(0)),     // light1 off
    ];
    print!("{}", rv_onecontrol::status::render_status(&readings));
}
