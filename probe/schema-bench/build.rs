//! Generates each format's code from schema/. The schema compilers are only needed for the
//! formats that are turned on: protox (Rust) for protobuf, the `capnp` tool for Cap'n Proto
//! and `flatc` for FlatBuffers.

fn main() {
    println!("cargo:rerun-if-changed=schema");
    #[cfg(feature = "prost")]
    {
        let fds = protox::compile(["bench.proto"], ["schema"]).expect("bench.proto");
        prost_build::Config::new().bytes(["."]).compile_fds(fds).expect("prost codegen");
    }
    #[cfg(feature = "capnp")]
    {
        capnpc::CompilerCommand::new()
            .src_prefix("schema")
            .file("schema/bench.capnp")
            .default_parent_module(vec!["codecs".into(), "cp".into()])
            .run()
            .expect("capnp tool");
    }
    if std::env::var_os("CARGO_FEATURE_FLATBUFFERS").is_some() {
        let out = std::env::var("OUT_DIR").unwrap();
        let flatc = std::env::var("FLATC").unwrap_or_else(|_| "flatc".into());
        let status = std::process::Command::new(flatc)
            .args(["--rust", "-o", &out, "schema/bench.fbs"])
            .status()
            .expect("flatc");
        assert!(status.success(), "flatc failed");
    }
}
