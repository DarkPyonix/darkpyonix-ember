fn main() {
    println!("cargo:rerun-if-changed=schema");
    let fds = protox::compile(["traffic.proto"], ["schema"]).expect("traffic.proto");
    prost_build::Config::new().compile_fds(fds).expect("prost codegen");
    capnpc::CompilerCommand::new()
        .src_prefix("schema")
        .file("schema/traffic.capnp")
        .default_parent_module(vec!["formats".into(), "cp".into()])
        .run()
        .expect("capnp tool");
    let out = std::env::var("OUT_DIR").unwrap();
    let flatc = std::env::var("FLATC").unwrap_or_else(|_| "flatc".into());
    let ok = std::process::Command::new(flatc).args(["--rust", "-o", &out, "schema/traffic.fbs"]).status().expect("flatc");
    assert!(ok.success(), "flatc failed");
}
