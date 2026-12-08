//! The driver bundle's Info.plist must name what the driver exports.

use mico_mic_driver::protocol::{FACTORY_FUNCTION, FACTORY_UUID, PLUGIN_TYPE_UUID};

#[test]
fn info_plist_names_the_factory() {
    let plist = std::fs::read_to_string(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../packaging/macos/driver-Info.plist"
    ))
    .unwrap();
    let factories = &plist[plist.find("<key>CFPlugInFactories</key>").unwrap()..];
    assert!(
        factories.contains(&format!(
            "<key>{FACTORY_UUID}</key>\n\t\t<string>{FACTORY_FUNCTION}</string>"
        )),
        "the factory UUID must map to {FACTORY_FUNCTION}"
    );
    let types = &plist[plist.find("<key>CFPlugInTypes</key>").unwrap()..];
    let after_type = &types[types
        .find(&format!("<key>{PLUGIN_TYPE_UUID}</key>"))
        .unwrap()..];
    assert!(
        after_type[..after_type.find("</array>").unwrap()].contains(FACTORY_UUID),
        "the AudioServerPlugIn type must list the factory"
    );
    assert!(
        plist.contains("<string>MicoMic</string>"),
        "the executable xtask builds"
    );
}

#[test]
fn the_factory_symbol_keeps_its_name() {
    // driver.rs exports `MicoMicFactory` with #[unsafe(no_mangle)] (macOS only)
    let src = include_str!("../src/driver.rs");
    assert!(src.contains(&format!("pub unsafe extern \"C\" fn {FACTORY_FUNCTION}(")));
}
