use sha2::{Digest, Sha256};
use std::{fs, path::Path};

fn sources(path: &Path, files: &mut Vec<std::path::PathBuf>) {
    for entry in fs::read_dir(path).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            sources(&path, files);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            files.push(path);
        }
    }
}

fn fingerprint(files: &[std::path::PathBuf]) -> String {
    let mut hash = Sha256::new();
    for path in files {
        println!("cargo:rerun-if-changed={}", path.display());
        let bytes = fs::read(path).unwrap();
        hash.update(path.to_string_lossy().as_bytes());
        hash.update((bytes.len() as u64).to_le_bytes());
        hash.update(bytes);
    }
    format!("{:x}", hash.finalize())
}

fn main() {
    println!("cargo:rerun-if-changed=src");
    // ponytail: one shared formula hash; split per factor if unrelated changes make full rebuilds costly.
    let formula = [
        "src/factors/alpha101.rs",
        "src/factors/mod.rs",
        "src/operators.rs",
    ]
    .map(Into::into);
    println!(
        "cargo:rustc-env=FACTOR_FORMULA_VERSION={}",
        fingerprint(&formula)
    );
    let mut files = vec![];
    sources(Path::new("src"), &mut files);
    files.extend(["Cargo.toml", "Cargo.lock", "build.rs"].map(Into::into));
    files.sort();
    println!(
        "cargo:rustc-env=FACTOR_CODE_VERSION={}",
        fingerprint(&files)
    );
}
