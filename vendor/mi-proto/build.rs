fn main() {
    let protos = [
        "proto/lyra.proto",
        "proto/auth.proto",
        "proto/mirror.proto",
        "proto/features.proto",
    ];
    for proto in protos {
        println!("cargo:rerun-if-changed={proto}");
    }
    prost_build::Config::new()
        // prost omits Eq for repeated message fields. PhysicalBody uses Eq
        // and the interface list contains only integral fields.
        .type_attribute(".hyperclix.proto.lyra.PhysicalSync", "#[derive(Eq)]")
        .protoc_executable(protoc_bin_vendored_win32::protoc_bin_path())
        .compile_protos(&protos, &["proto"])
        .expect("compile frozen HyperClix protobuf schemas");
}
