//! Generates the schema types from `proto/work.proto`.

fn main() {
    println!("cargo:rerun-if-changed=proto/work.proto");
    // Only the `work` layer has a schema.
    if std::env::var_os("CARGO_FEATURE_WORK").is_none() {
        return;
    }
    let descriptors = protox::compile(["work.proto"], ["proto"]).expect("proto/work.proto does not compile");
    prost_build::Config::new()
        .compile_fds(descriptors)
        .expect("the work schema types could not be generated");
}
