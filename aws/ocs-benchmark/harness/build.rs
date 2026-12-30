/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

//! Record the source, compiler, and measured crate versions.
//!
//! A source bundle has no Git history. In a bundle, use the `build-info.json` file from
//! `scripts/make-bundle.py`.

use std::path::Path;
use std::process::Command;

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("set by cargo");
    let manifest_dir = Path::new(&manifest_dir);
    let build_info = manifest_dir.join("build-info.json");
    // Watching a file that does not exist would rebuild every time.
    if build_info.exists() {
        println!("cargo:rerun-if-changed={}", build_info.display());
    }
    println!("cargo:rerun-if-changed=Cargo.lock");

    let recorded = std::fs::read_to_string(&build_info).unwrap_or_default();
    let commit = json_string(&recorded, "commit")
        .or_else(|| git(manifest_dir, &["rev-parse", "--short=9", "HEAD"]))
        .unwrap_or_else(|| "unknown".into());
    let branch = json_string(&recorded, "branch")
        .or_else(|| git(manifest_dir, &["rev-parse", "--abbrev-ref", "HEAD"]))
        .unwrap_or_else(|| "unknown".into());
    let commit_date = json_string(&recorded, "commit_date")
        .or_else(|| git(manifest_dir, &["log", "-1", "--format=%cs"]))
        .unwrap_or_else(|| "unknown".into());
    let dirty = json_string(&recorded, "dirty").unwrap_or_else(|| {
        match git(
            manifest_dir,
            &["status", "--porcelain", "--untracked-files=no"],
        ) {
            Some(changes) if changes.is_empty() => "false".into(),
            Some(_) => "true".into(),
            None => "unknown".into(),
        }
    });
    // A bundle can use benchmark code that is newer than its SDK code.
    let harness_commit = json_string(&recorded, "harness_commit").unwrap_or_else(|| commit.clone());
    println!("cargo:rustc-env=OCS_HARNESS_COMMIT={harness_commit}");
    // A bundle records the benchmark commit state and source digest separately.
    let harness_dirty = json_string(&recorded, "harness_dirty").unwrap_or_else(|| "unknown".into());
    let harness_hash = json_string(&recorded, "harness_hash").unwrap_or_default();
    println!("cargo:rustc-env=OCS_HARNESS_DIRTY={harness_dirty}");
    println!("cargo:rustc-env=OCS_HARNESS_HASH={harness_hash}");
    if recorded.is_empty() {
        // Without build-info.json, Git supplies the build metadata.
        if let Some(git_dir) = git(manifest_dir, &["rev-parse", "--absolute-git-dir"]) {
            println!("cargo:rerun-if-changed={git_dir}/HEAD");
            println!("cargo:rerun-if-changed={git_dir}/index");
        }
    }
    println!("cargo:rustc-env=OCS_COMMIT={commit}");
    println!("cargo:rustc-env=OCS_BRANCH={branch}");
    println!("cargo:rustc-env=OCS_COMMIT_DATE={commit_date}");
    println!("cargo:rustc-env=OCS_DIRTY={dirty}");

    let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".into());
    let rustc_version = Command::new(rustc)
        .arg("--version")
        .output()
        .ok()
        .and_then(|out| String::from_utf8(out.stdout).ok())
        .map(|version| version.trim().to_owned())
        .unwrap_or_else(|| "unknown".into());
    println!("cargo:rustc-env=OCS_RUSTC_VERSION={rustc_version}");
    println!(
        "cargo:rustc-env=OCS_RUSTFLAGS={}",
        std::env::var("CARGO_ENCODED_RUSTFLAGS")
            .unwrap_or_default()
            .replace('\u{1f}', " ")
    );
    println!(
        "cargo:rustc-env=OCS_PROFILE={}",
        std::env::var("PROFILE").unwrap_or_default()
    );
    println!(
        "cargo:rustc-env=OCS_OPT_LEVEL={}",
        std::env::var("OPT_LEVEL").unwrap_or_default()
    );

    // Cargo does not tell a build script the LTO and codegen-units settings, so read them from the manifest.
    println!("cargo:rerun-if-changed=Cargo.toml");
    let manifest = std::fs::read_to_string(manifest_dir.join("Cargo.toml")).unwrap_or_default();
    let lto = manifest
        .lines()
        .find_map(|line| line.strip_prefix("lto = "))
        .map(|value| value.trim().trim_matches('"').to_owned())
        .unwrap_or_else(|| "default".into());
    println!("cargo:rustc-env=OCS_LTO={lto}");
    let codegen_units = manifest
        .lines()
        .find_map(|line| line.strip_prefix("codegen-units = "))
        .map(|value| value.trim().to_owned())
        .unwrap_or_else(|| "default".into());
    println!("cargo:rustc-env=OCS_CODEGEN_UNITS={codegen_units}");

    // Record serde and resolver metadata because both depend on code and settings outside this directory.
    let clients = manifest_dir.join("../build/smithyprojections/ocs-benchmark");
    let mut serde = Vec::new();
    let mut resolver = Vec::new();
    for client in [
        "ocs-aws-json-1-0",
        "ocs-rpc-v2-cbor",
        "ocs-aws-query",
        "ocs-rest-json-1",
        "ocs-rest-xml",
    ] {
        let src = clients.join(client).join("rust-client-codegen/src");
        println!("cargo:rerun-if-changed={}", src.join("lib.rs").display());
        let lib = std::fs::read_to_string(src.join("lib.rs")).unwrap_or_default();
        serde.push(if lib.contains("mod schema_serde") {
            "schema"
        } else if lib.contains("mod protocol_serde") {
            "legacy"
        } else {
            "unknown"
        });
        let endpoint = std::fs::read_to_string(src.join("config/endpoint.rs")).unwrap_or_default();
        resolver.push(if endpoint.is_empty() {
            "unknown"
        } else if endpoint.contains("BddNode") {
            "bdd"
        } else {
            "rule-tree"
        });
    }
    println!("cargo:rustc-env=OCS_SERDE={}", one_or_mixed(&serde));
    println!(
        "cargo:rustc-env=OCS_ENDPOINT_RESOLVER={}",
        one_or_mixed(&resolver)
    );

    // Cargo.lock can contain unused major versions. Keep the newest version of each measured crate.
    // Include dial9 only when the build enables it.
    println!("cargo:rerun-if-env-changed=CARGO_FEATURE_DIAL9");
    let dial9 = std::env::var_os("CARGO_FEATURE_DIAL9").is_some();
    let lock = std::fs::read_to_string(manifest_dir.join("Cargo.lock")).unwrap_or_default();
    let wanted = [
        "aws-runtime",
        "aws-sigv4",
        "aws-smithy-runtime",
        "aws-smithy-runtime-api",
        "aws-smithy-http-client",
        "aws-smithy-types",
        "tokio",
        "hyper",
        "hyper-util",
        "rustls",
        "aws-lc-rs",
        "dial9",
    ];
    let mut versions: Vec<(String, String)> = Vec::new();
    let mut name = None;
    for line in lock.lines() {
        if let Some(value) = line.strip_prefix("name = ") {
            name = Some(value.trim_matches('"').to_owned());
        } else if let (Some(value), Some(current)) =
            (line.strip_prefix("version = "), name.as_ref())
        {
            let version = value.trim_matches('"').to_owned();
            if wanted.contains(&current.as_str()) && (dial9 || current != "dial9") {
                match versions.iter_mut().find(|(seen, _)| seen == current) {
                    Some((_, kept)) if version_key(&version) > version_key(kept) => *kept = version,
                    Some(_) => {}
                    None => versions.push((current.clone(), version)),
                }
            }
            name = None;
        }
    }
    let versions: Vec<String> = versions
        .iter()
        .map(|(name, version)| format!("{name} {version}"))
        .collect();
    println!("cargo:rustc-env=OCS_CRATE_VERSIONS={}", versions.join(","));
}

/// Order numeric version components. Treat a nonnumeric component as zero.
fn one_or_mixed(values: &[&str]) -> String {
    if values.iter().all(|value| *value == values[0]) {
        values[0].to_string()
    } else {
        format!("mixed ({})", values.join(" "))
    }
}

fn version_key(version: &str) -> Vec<u64> {
    version
        .split(['.', '-', '+'])
        .map(|part| part.parse().unwrap_or(0))
        .collect()
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

/// Read a string from the flat JSON object that `make-bundle.py` writes.
fn json_string(json: &str, key: &str) -> Option<String> {
    let start = json.find(&format!("\"{key}\""))?;
    let rest = &json[start + key.len() + 2..];
    let rest = rest
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .strip_prefix('"')?;
    Some(rest[..rest.find('"')?].to_owned())
}
