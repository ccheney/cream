use prost::Message;
use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let proto_root = manifest_dir.join("../../../packages/proto");
    let scanner_proto = proto_root.join("cream/v1/scanner.proto");

    println!("cargo:rerun-if-changed={}", scanner_proto.display());

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let descriptor_path = out_dir.join("cream_scanner_descriptor.pb");
    let status = Command::new("buf")
        .arg("build")
        .arg("--path")
        .arg("cream/v1/scanner.proto")
        .arg("--output")
        .arg(&descriptor_path)
        .current_dir(&proto_root)
        .status()
        .expect("Failed to run buf build");

    assert!(
        status.success(),
        "buf build failed; ensure buf is installed and available in PATH"
    );

    let descriptor_bytes =
        fs::read(&descriptor_path).expect("Failed to read buf descriptor set output");
    let fds = prost_types::FileDescriptorSet::decode(&*descriptor_bytes)
        .expect("Failed to decode descriptor set");

    tonic_prost_build::configure()
        .build_client(true)
        .build_server(false)
        .compile_fds(fds)
        .expect("Failed to compile scanner protobuf definitions");
}
