use std::{env, fs, path::PathBuf, process::Command};

fn main() {
    println!("cargo:rerun-if-changed=todo-board.rc");
    println!("cargo:rerun-if-changed=todo-board.ico");
    for name in [
        "RC",
        "WindowsSdkVerBinPath",
        "WindowsSdkDir",
        "ProgramFiles(x86)",
    ] {
        println!("cargo:rerun-if-env-changed={name}");
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows")
        || env::var("CARGO_CFG_TARGET_ENV").as_deref() != Ok("msvc")
    {
        return;
    }
    let output = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("todo-board.res");
    let rc = resource_compiler();
    let status = Command::new(&rc)
        .arg("/nologo")
        .arg("/fo")
        .arg(&output)
        .arg("todo-board.rc")
        .status()
        .unwrap_or_else(|err| {
            panic!(
                "cannot run {}: {err}; install the Windows SDK or set RC",
                rc.display()
            )
        });
    assert!(
        status.success(),
        "Windows resource compiler failed: {status}"
    );
    println!("cargo:rustc-link-arg={}", output.display());
}

fn resource_compiler() -> PathBuf {
    if let Some(path) = env::var_os("RC") {
        return path.into();
    }
    let arch = match env::var("HOST").unwrap_or_default().split('-').next() {
        Some("aarch64") => "arm64",
        Some("i686") => "x86",
        _ => "x64",
    };
    let sdk = env::var_os("WindowsSdkDir").map(PathBuf::from).or_else(|| {
        env::var_os("ProgramFiles(x86)")
            .map(PathBuf::from)
            .map(|dir| dir.join("Windows Kits").join("10"))
    });
    let version_bin = env::var_os("WindowsSdkVerBinPath")
        .map(PathBuf::from)
        .map(|bin| bin.join(arch).join("rc.exe"))
        .filter(|p| p.is_file());
    version_bin
        .or_else(|| {
            fs::read_dir(sdk?.join("bin"))
                .ok()?
                .filter_map(Result::ok)
                .filter_map(|entry| {
                    let version: Vec<u32> = entry
                        .file_name()
                        .to_str()?
                        .split('.')
                        .map(str::parse)
                        .collect::<Result<_, _>>()
                        .ok()?;
                    let rc = entry.path().join(arch).join("rc.exe");
                    rc.is_file().then_some((version, rc))
                })
                .max_by(|a, b| a.0.cmp(&b.0))
                .map(|(_, rc)| rc)
        })
        .unwrap_or_else(|| PathBuf::from("rc.exe"))
}
