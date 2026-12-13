//! Generates the schema types from `proto/work.proto`.
//!
//! Only the `work` layer has a schema, and its code generators (`protox`, `prost-build`) are
//! optional build dependencies that the feature turns on. Cargo compiles this script with the
//! package's features as `cfg`s, so the generator calls are compiled only with `work`.

fn main() {
    println!("cargo:rerun-if-changed=proto/work.proto");
    #[cfg(feature = "work")]
    generate();
}

#[cfg(feature = "work")]
fn generate() {
    let descriptors = protox::compile(["work.proto"], ["proto"]).expect("proto/work.proto does not compile");
    prost_build::Config::new()
        .skip_debug([".ember.work.v1.OseLaunched", ".ember.work.v1.TermCreate", ".ember.work.v1.EditorVsix"])
        .compile_fds(descriptors)
        .expect("the work schema types could not be generated");
}
