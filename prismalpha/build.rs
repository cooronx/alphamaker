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
    let mut files = vec![];
    sources(Path::new("src"), &mut files);
    files.extend(["Cargo.toml", "Cargo.lock", "build.rs"].map(Into::into));
    // 独立的单元测试文件不参与因子版本计算。
    files.retain(|path| !path.ends_with("tests.rs"));
    files.sort();
    println!(
        "cargo:rustc-env=PRISMALPHA_BUILD_VERSION={}",
        fingerprint(&files)
    );

    // 回测、报告、命令行和存储变更不影响原始因子的增量兼容性。
    files.retain(|path| {
        path.starts_with("src/data")
            || path.starts_with("src/domain")
            || path.starts_with("src/sources")
            || (path.starts_with("src/factors") && path != Path::new("src/factors/store.rs"))
            || path == Path::new("Cargo.toml")
            || path == Path::new("Cargo.lock")
    });
    println!(
        "cargo:rustc-env=FACTOR_CODE_VERSION={}",
        fingerprint(&files)
    );
    files.retain(|path| path.starts_with("src/factors"));
    println!(
        "cargo:rustc-env=FACTOR_FORMULA_VERSION={}",
        fingerprint(&files)
    );
}
