//! Offline demo of the status renderer using reference-capture values.
//! Run: cargo run --example demo_status
use rv_onecontrol::status::{Registry, Sample};

fn main() {
    let mut reg = Registry::default();
    reg.name(0x27, "Grey tank");
    reg.name(0x60, "Black tank 2");
    reg.name(0x46, "Fuel");
    reg.name(0x2a, "Fresh tank");
    reg.name(0xa6, "Accent light");

    let readings = vec![
        reg.resolve(0x2a, Sample::Byte(0)),
        reg.resolve(0x27, Sample::Byte(100)),
        reg.resolve(0x60, Sample::Byte(100)),
        reg.resolve(0x46, Sample::Byte(22)),
        reg.resolve(0x7c, Sample::Volts(13.2)),
        reg.resolve(
            0xa6,
            Sample::Light {
                on: true,
                v: [0xc8, 0x82, 0xd2],
            },
        ),
        reg.resolve(0xd4, Sample::Byte(0)),
        reg.resolve(0x4d, Sample::Byte(1)),
        reg.resolve(0x67, Sample::Byte(0)),
    ];
    print!("{}", rv_onecontrol::status::render_status(&readings));
}
