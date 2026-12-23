//! The Oodle libraries Epic publishes, and where each one is.

/// One Oodle library in Epic's downloads.
///
/// The values come from `Engine/Build/Commit.gitdeps.xml` in
/// <https://github.com/UnrealEngine/UnrealEngine> at `16d75d84714512edfb744e1fd0a59e9c74d57873`.
#[derive(Debug)]
pub struct Library {
    pub file_name: &'static str,
    /// The gzip file holding it, relative to Epic's dependency server.
    pub(crate) pack: &'static str,
    /// The library's place in the unpacked file.
    pub(crate) offset: usize,
    pub(crate) size: usize,
    pub(crate) sha1: &'static str,
}

impl Library {
    /// The 64-bit Windows DLL, which programs that cannot link Oodle load when they run.
    ///
    /// It is `Engine/Source/Programs/Shared/EpicGames.Oodle/2.9.10/runtimes/win-x64`, the newest
    /// version Epic publishes as a DLL.
    pub const WINDOWS_DLL: Self = Self {
        file_name: "oo2core.dll",
        pack: "UnrealEngine-27563807/51bf6515dd35ac8361c9a324b6deb1736a61240c",
        offset: 1_240_856,
        size: 637_952,
        sha1: "b5120a64e2756eb99978a9ddc4fb36939a3d4cfe",
    };

    /// The static library to link on a target, or `None` when Epic publishes none.
    ///
    /// These are in `Engine/Source/Runtime/OodleDataCompression/Sdks/2.9.16/lib`.
    #[must_use]
    pub fn to_link(target_os: &str, target_arch: &str) -> Option<Self> {
        Some(match (target_os, target_arch) {
            ("windows", "x86_64") => Self {
                file_name: "oo2core_win64.lib",
                pack: "UnrealEngine-51699387/34e02300d88a7ad5c4e7f0e3a2ce4d1dd3ba71e7",
                offset: 8,
                size: 9_332_522,
                sha1: "b3fefb3831219c7159ed1c345c71416613d632bf",
            },
            ("linux", "x86_64") => Self {
                file_name: "liboo2corelinux64.a",
                pack: "UnrealEngine-51699387/6bcc8fea2ab4cf5e41f8a6b1685eed7488c59591",
                offset: 8,
                size: 9_010_850,
                sha1: "5ac99d5d3a65713ee67d3966ce8b865b0cb433f3",
            },
            ("linux", "aarch64") => Self {
                file_name: "liboo2corelinuxarm64.a",
                pack: "UnrealEngine-51699387/b50e3534f27da9d54357ef19d4a1c7f3fb93ea21",
                offset: 993_600,
                size: 1_085_176,
                sha1: "0e56d737cfc54a94e41929438b90089adf4d8485",
            },
            ("macos", _) => Self {
                file_name: "liboo2coremac64.a",
                pack: "UnrealEngine-51699387/d55ed99f008e12aa1e4f4412ef0bf380ee9761ca",
                offset: 8,
                size: 10_583_152,
                sha1: "4a85c6d8be59c64b3a670dbc47cacaca93598e6a",
            },
            _ => return None,
        })
    }

    /// The name a linker takes for this library.
    #[must_use]
    pub fn link_name(&self) -> &'static str {
        let name = self.file_name;
        let name = name.strip_prefix("lib").unwrap_or(name);
        name.split_once('.').map_or(name, |(name, _)| name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_names_drop_what_the_linker_adds() {
        let name = |os, arch| Library::to_link(os, arch).map(|library| library.link_name());
        assert_eq!(name("windows", "x86_64"), Some("oo2core_win64"));
        assert_eq!(name("linux", "x86_64"), Some("oo2corelinux64"));
        assert_eq!(name("linux", "aarch64"), Some("oo2corelinuxarm64"));
        assert_eq!(name("macos", "aarch64"), Some("oo2coremac64"));
        assert_eq!(name("haiku", "x86_64"), None);
    }
}
