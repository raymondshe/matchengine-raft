fn main() -> Result<(), Box<dyn std::error::Error>> {
    for proto in [
        "proto/raft_ledger.proto",
        "proto/raft_perp.proto",
        "proto/raft_options.proto",
        "proto/raft_delivery.proto",
    ] {
        println!("cargo:rerun-if-changed={proto}");
    }

    let protoc = protoc_bin_vendored::protoc_bin_path()?;
    unsafe {
        std::env::set_var("PROTOC", protoc);
    }

    tonic_prost_build::configure()
        .build_client(true)
        .build_server(true)
        .bytes(".")
        .compile_protos(
            &[
                "proto/raft_ledger.proto",
                "proto/raft_perp.proto",
                "proto/raft_options.proto",
                "proto/raft_delivery.proto",
            ],
            &["proto"],
        )?;

    Ok(())
}
