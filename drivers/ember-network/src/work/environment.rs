//! The node's environment description ([`EnvInfo`]) to and from its work frame,
//! [`NodeEnvironment`] in a [`NodeDescription`] (SPEC `FR-X9n`).

use std::path::PathBuf;

use ember_platform::types::{EnvInfo, Toolchain as PlatformToolchain};

use super::{NodeDescription, NodeEnvironment, Toolchain};

/// The frame of `env`. `os` and `arch` are not part of it: [`NodeDescription`] carries them.
pub fn encode(env: &EnvInfo) -> NodeEnvironment {
    let path = |p: &PathBuf| p.display().to_string();
    NodeEnvironment {
        os_version: env.os_version.clone(),
        kernel: env.kernel.clone(),
        hostname: env.hostname.clone(),
        user: env.user.clone(),
        home: env.home.as_ref().map(path),
        shell: env.shell.clone(),
        roots: env.roots.iter().map(path).collect(),
        toolchains: env
            .toolchains
            .iter()
            .map(|(name, tool)| (name.clone(), Toolchain { path: path(&tool.path), version: tool.version.clone() }))
            .collect(),
    }
}

/// The environment a description carries, or `None` when the `Describe` did not ask for it.
pub fn decode(description: NodeDescription) -> Option<EnvInfo> {
    let environment = description.environment?;
    Some(EnvInfo {
        os: description.os,
        os_version: environment.os_version,
        kernel: environment.kernel,
        arch: description.arch,
        hostname: environment.hostname,
        user: environment.user,
        home: environment.home.map(PathBuf::from),
        shell: environment.shell,
        roots: environment.roots.into_iter().map(PathBuf::from).collect(),
        toolchains: environment
            .toolchains
            .into_iter()
            .map(|(name, tool)| (name, PlatformToolchain { path: PathBuf::from(tool.path), version: tool.version }))
            .collect(),
    })
}
