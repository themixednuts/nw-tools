//! Links Oodle, which `nw-oodle` downloads from Epic Games.

fn main() {
    println!("cargo::rustc-check-cfg=cfg(oodle_provider)");
    println!("cargo::rerun-if-env-changed=OODLE_LIB_DIR");

    #[cfg(feature = "oodle")]
    oodle::link();
}

#[cfg(feature = "oodle")]
mod oodle {
    use std::{
        env,
        path::{Path, PathBuf},
    };

    use nw_oodle::Library;

    pub fn link() {
        let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
        let target_arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
        let Some(library) = Library::to_link(&target_os, &target_arch) else {
            println!(
                "cargo::warning=Epic publishes no Oodle library for {target_arch} {target_os}, \
                 so reading and writing Oodle entries will fail"
            );
            return;
        };
        let path = match locate(&library) {
            Ok(path) => path,
            Err(error) => {
                println!(
                    "cargo::error=Reading New World's paks needs the Oodle library, but {error}. \
                     To use a copy you have, set OODLE_LIB_DIR to the directory with {}",
                    library.file_name
                );
                return;
            }
        };

        println!("cargo::rerun-if-changed={}", path.display());
        let directory = path.parent().unwrap_or(Path::new("."));
        println!("cargo::rustc-link-search=native={}", directory.display());
        println!("cargo::rustc-link-lib=static={}", library.link_name());
        if target_os == "linux" {
            println!("cargo::rustc-link-lib=dylib=stdc++");
        }
        println!("cargo::rustc-cfg=oodle_provider");
    }

    fn locate(library: &Library) -> Result<PathBuf, String> {
        let Some(directory) = env::var_os("OODLE_LIB_DIR").filter(|value| !value.is_empty()) else {
            return library.fetch().map_err(|error| error.to_string());
        };
        let path = PathBuf::from(directory).join(library.file_name);
        if path.is_file() {
            Ok(path)
        } else {
            Err(format!("{} is not a file", path.display()))
        }
    }
}
