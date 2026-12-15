// SPDX-License-Identifier: GPL-3.0-or-later
// Include only the shipped Python sources and Harness definitions, never a
// developer's bytecode, virtual environment or other files from the checkout.
use std::{env, fs, path::Path};

fn main() {
    let source = "../../agent/jewel_agent";
    println!("cargo:rerun-if-changed={source}");
    let mut files = Vec::new();
    for (dir, suffix) in [
        ("", ".py"),
        ("harness/", ".toml"),
        ("harness/profiles/", ".toml"),
    ] {
        for entry in fs::read_dir(format!("{source}/{dir}")).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            if name.ends_with(suffix) && entry.file_type().unwrap().is_file() {
                let relative = format!("{dir}{name}");
                let path = format!("/{source}/{relative}");
                files.push(format!("({relative:?},include_bytes!(concat!(env!(\"CARGO_MANIFEST_DIR\"),{path:?})) as &[u8])"));
            }
        }
    }
    files.sort();
    let out = env::var_os("OUT_DIR").unwrap();
    fs::write(
        Path::new(&out).join("agent.rs"),
        format!("&[{}]", files.join(",")),
    )
    .unwrap();
}
