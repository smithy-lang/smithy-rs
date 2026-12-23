/*
 * Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
 * SPDX-License-Identifier: Apache-2.0
 */

use std::collections::HashSet;
use std::fs::read_to_string;
use std::ops::Deref;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use cargo_toml::{Manifest, Package};
use serde::de::DeserializeOwned;
use serde::Deserialize;

use crate::anchor::replace_anchor;
use crate::lint::LintError;
use crate::{all_cargo_tomls, repo_root, Check, Fix, Lint};

macro_rules! return_errors {
    ($errs: expr) => {
        match $errs {
            Ok(res) => res,
            Err(errs) => return Ok(errs),
        }
    };
}

#[derive(Deserialize)]
struct DocsRsMetadata {
    docs: Docs,
}

/// Convenience wrapper to expose fields of the inner struct on the outer struct
impl Deref for DocsRsMetadata {
    type Target = Metadata;

    fn deref(&self) -> &Self::Target {
        &self.docs.rs
    }
}

#[derive(Deserialize)]
struct Docs {
    rs: Metadata,
}

#[derive(Deserialize)]
struct Metadata {
    #[serde(rename = "all-features")]
    all_features: bool,
    /// The features a documentation build enables, for a crate that cannot use `all-features`.
    #[serde(default)]
    features: Vec<String>,
    targets: Vec<String>,
    #[serde(rename = "rustdoc-args")]
    rustdoc_args: Vec<String>,
}

const RUST_SDK_TEAM: &str = "AWS Rust SDK Team <aws-sdk-rust@amazon.com>";
const SERVER_TEAM: &str = "Smithy Rust Server <smithy-rs-server@amazon.com>";
const SERVER_CRATES: &[&str] = &[
    "aws-smithy-http-server",
    "aws-smithy-http-server-python",
    "aws-smithy-http-server-typescript",
    "aws-smithy-legacy-http-server",
];

/// Check crate licensing
///
/// Validates that:
/// - `[package.license]` is set to `Apache-2.0`
/// - A `LICENSE` file is present in the same directory as the `Cargo.toml` file
pub(crate) struct CrateLicense;

impl Lint for CrateLicense {
    fn name(&self) -> &str {
        "Crate licensing"
    }

    fn files_to_check(&self) -> Result<Vec<PathBuf>> {
        Ok(all_cargo_tomls()?.collect())
    }
}

impl Check for CrateLicense {
    fn check(&self, path: impl AsRef<Path>) -> Result<Vec<LintError>> {
        let package = return_errors!(package(&path)?);
        check_crate_license(package, path)
    }
}

fn check_crate_license(package: Package, path: impl AsRef<Path>) -> Result<Vec<LintError>> {
    let mut errors = vec![];
    match package.license {
        Some(license) if license.as_ref().unwrap() == "Apache-2.0" => {}
        incorrect_license => errors.push(LintError::new(format!(
            "invalid license: {incorrect_license:?}"
        ))),
    };
    if !path
        .as_ref()
        .parent()
        .expect("path must have parent")
        .join("LICENSE")
        .exists()
    {
        errors.push(LintError::new("LICENSE file missing"));
    }
    Ok(errors)
}

/// Checks that the `author` field of the crate is either the Rust SDK team or the server SDK Team
pub(crate) struct CrateAuthor;

impl Lint for CrateAuthor {
    fn name(&self) -> &str {
        "Crate author"
    }

    fn files_to_check(&self) -> Result<Vec<PathBuf>> {
        Ok(all_cargo_tomls()?.collect())
    }
}

impl Check for CrateAuthor {
    fn check(&self, path: impl AsRef<Path>) -> Result<Vec<LintError>> {
        let package = return_errors!(package(path)?);
        check_crate_author(package)
    }
}

fn manifest<T>(path: impl AsRef<Path>) -> Result<Manifest<T>>
where
    T: DeserializeOwned,
{
    Manifest::from_path_with_metadata(path).context("failed to parse Cargo.toml")
}

fn package_from_manifest<T>(
    manifest: Manifest<T>,
) -> std::result::Result<Package<T>, Vec<LintError>> {
    match manifest.package {
        Some(package) => Ok(package),
        None => Err(vec![LintError::new("missing `[package]` section")]),
    }
}

fn package<T>(path: impl AsRef<Path>) -> Result<std::result::Result<Package<T>, Vec<LintError>>>
where
    T: DeserializeOwned,
{
    Ok(package_from_manifest(manifest(path)?))
}

fn check_crate_author(package: Package) -> Result<Vec<LintError>> {
    let mut errors = vec![];
    let expected_author = if SERVER_CRATES.contains(&package.name.as_str()) {
        SERVER_TEAM
    } else {
        RUST_SDK_TEAM
    };
    if !package
        .authors
        .as_ref()
        .unwrap()
        .iter()
        .any(|s| s == expected_author)
    {
        errors.push(LintError::new(format!(
            "missing `{}` in package author list ({:?})",
            expected_author, package.authors
        )));
    }
    Ok(errors)
}

pub(crate) struct DocsRs;

impl Lint for DocsRs {
    fn name(&self) -> &str {
        "Cargo.toml package.metadata.docs.rs"
    }

    fn files_to_check(&self) -> Result<Vec<PathBuf>> {
        Ok(all_cargo_tomls()?
            // This crate satisfies the rule below on its own now: it owns `rustls-aws-lc-fips`,
            // sets `all-features = false` and names the features to document. Its exception is
            // kept all the same, so this change starts checking no file that was not checked
            // before.
            .filter(|path| !path.to_string_lossy().contains("aws-smithy-http-client"))
            .collect())
    }
}

impl Fix for DocsRs {
    fn fix(&self, path: impl AsRef<Path>) -> Result<(Vec<LintError>, String)> {
        let contents = read_to_string(&path)?;
        let updated = fix_docs_rs(&contents)?;
        let manifest = match manifest::<DocsRsMetadata>(&path) {
            Ok(manifest) => manifest,
            Err(errs) => return Ok((vec![LintError::new(format!("{errs}"))], updated)),
        };
        let documentable = !has_undocumentable_feature(&manifest);
        let package = match package_from_manifest(manifest) {
            Ok(package) => package,
            Err(errs) => return Ok((errs, updated)),
        };
        let lint_errors = check_docs_rs(&package, documentable);
        if lint_errors.is_empty() {
            // The section is already right, so leave it alone. A crate that names its features
            // would otherwise get the default block back, undoing the reason they are named.
            return Ok((lint_errors, contents));
        }
        Ok((lint_errors, updated))
    }
}

/// Whether some feature of this crate must stay out of a documentation build.
///
/// A feature reaching the FIPS 140-3 validated build of AWS-LC pulls in `aws-lc-fips-sys`, which is
/// compiled from source and needs CMake, Go and Perl. `cargo doc` compiles the dependencies of every
/// feature it enables, so such a crate cannot be documented with `all-features` on a host that has
/// only a Rust toolchain, and Cargo cannot exclude one feature from `--all-features`.
fn has_undocumentable_feature<T>(manifest: &Manifest<T>) -> bool {
    manifest
        .features
        .iter()
        .any(|(name, deps)| name.contains("fips") || deps.iter().any(|dep| dep.contains("fips")))
}

/// Check Cargo.toml for a valid docs.rs metadata section
///
/// This function validates:
/// - it is valid TOML
/// - it contains a package.metadata.docs.rs section
/// - All of the standard docs.rs settings are respected
///
/// `documentable` is false for a crate carrying a feature a documentation build must not enable,
/// which is the one case where `all-features` is wrong rather than required. See
/// [`has_undocumentable_feature`].
fn check_docs_rs(package: &Package<DocsRsMetadata>, documentable: bool) -> Vec<LintError> {
    let metadata = match &package.metadata {
        Some(metadata) => metadata,
        None => return vec![LintError::new("missing docs.rs metadata section")],
    };
    let mut errs = vec![];
    match (documentable, metadata.all_features) {
        (true, false) => errs.push(LintError::new("all-features must be set to true")),
        (false, true) => errs.push(LintError::new(
            "a crate with a feature a documentation build cannot enable must set \
             all-features = false and name the features to document",
        )),
        (false, false) if metadata.features.is_empty() => errs.push(LintError::new(
            "all-features is false, so features must name the features to document",
        )),
        _ => {}
    }
    if metadata.targets != ["x86_64-unknown-linux-gnu"] {
        errs.push(LintError::new(
            "targets must be pruned to linux only `x86_64-unknown-linux-gnu`",
        ))
    }
    if metadata.rustdoc_args != ["--cfg", "docsrs"] {
        errs.push(LintError::new(
            "rustdoc args must be [\"--cfg\", \"docsrs\"]",
        ));
    }
    errs
}

const DEFAULT_DOCS_RS_SECTION: &str = r#"
all-features = true
targets = ["x86_64-unknown-linux-gnu"]
cargo-args = ["-Zunstable-options", "-Zrustdoc-scrape-examples"]
rustdoc-args = ["--cfg", "docsrs"]
"#;

/// Set the default docs.rs anchor block
///
/// `[package.metadata.docs.rs]` is used as the head anchor. A comment `# End of docs.rs metadata` is used
/// as the tail anchor.
fn fix_docs_rs(contents: &str) -> Result<String> {
    let mut new = contents.to_string();
    replace_anchor(
        &mut new,
        &("[package.metadata.docs.rs]", "# End of docs.rs metadata"),
        DEFAULT_DOCS_RS_SECTION,
        None,
    )?;
    Ok(new)
}

#[derive(Deserialize)]
struct SmithyRsMetadata {
    #[serde(rename = "smithy-rs-release-tooling")]
    smithy_rs_release_tooling: ToolingMetadata,
}

#[derive(Deserialize)]
struct ToolingMetadata {
    stable: bool,
}

pub(crate) struct StableCratesExposeStableCrates {
    stable_crates: HashSet<String>,
}

impl StableCratesExposeStableCrates {
    pub(crate) fn new() -> Result<Self> {
        let mut stable_crates = all_cargo_tomls()?
            .flat_map(crate_is_stable)
            .map(|c| c.replace('-', "_"))
            .collect::<HashSet<_>>();
        for crte in [
            "tokio",
            "hyper",
            "http",
            "bytes",
            "http-body",
            "aws-smithy-eventstream",
        ] {
            stable_crates.insert(crte.replace('-', "_"));
        }

        Ok(Self { stable_crates })
    }
}
impl Lint for StableCratesExposeStableCrates {
    fn name(&self) -> &str {
        "StableCratesExposeStableCrates"
    }

    fn files_to_check(&self) -> Result<Vec<PathBuf>> {
        Ok(all_cargo_tomls()?.collect())
    }
}

pub(crate) struct SdkExternalLintsExposesStableCrates {
    checker: StableCratesExposeStableCrates,
}

impl SdkExternalLintsExposesStableCrates {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            checker: StableCratesExposeStableCrates::new()?,
        })
    }
}

impl Lint for SdkExternalLintsExposesStableCrates {
    fn name(&self) -> &str {
        "sdk-external-types exposes stable types"
    }

    fn files_to_check(&self) -> Result<Vec<PathBuf>> {
        Ok(vec![repo_root().join("aws/sdk/sdk-external-types.toml")])
    }
}

impl Check for SdkExternalLintsExposesStableCrates {
    fn check(&self, path: impl AsRef<Path>) -> Result<Vec<LintError>> {
        Ok(self
            .checker
            .check_external_types(path)?
            .iter()
            .filter(|it| it != &"aws_smithy_http") // currently exposed for transcribe streaming
            .map(|crte| {
                LintError::new(format!(
                    "the list of allowed SDK external types contained unstable crate {crte}"
                ))
            })
            .collect())
    }
}

impl Check for StableCratesExposeStableCrates {
    fn check(&self, path: impl AsRef<Path>) -> Result<Vec<LintError>> {
        let manifest: Manifest<SmithyRsMetadata> = match manifest(path.as_ref()) {
            // if the manifest doesn't parse, someone else figured that out
            Err(_) => return Ok(vec![]),
            Ok(m) => m,
        };
        // Proc-macro crates don't expose types in their public API
        if manifest.lib.as_ref().is_some_and(|lib| lib.proc_macro) {
            return Ok(vec![]);
        }
        let parsed = match package_from_manifest(manifest) {
            Ok(pkg) => pkg,
            // if there is something wrong, someone figured that out too
            Err(_errs) => return Ok(vec![]),
        };
        self.check_stable_crates_only_expose_stable_crates(parsed, path)
    }
}

#[derive(Deserialize)]
struct ExternalTypes {
    allowed_external_types: Vec<String>,
}

impl StableCratesExposeStableCrates {
    /// returns a list of unstable types exposed by this list
    fn check_external_types(&self, external_types: impl AsRef<Path>) -> Result<Vec<String>> {
        let external_types =
            toml::from_str::<ExternalTypes>(&read_to_string(external_types.as_ref())?)
                .context("invalid external types format")?;
        let mut errs = vec![];
        for tpe in external_types.allowed_external_types {
            let referenced_crate = tpe.split_once("::").map(|(pkg, _r)| pkg).unwrap_or(&tpe);
            if !self.stable_crates.contains(referenced_crate) {
                errs.push(referenced_crate.to_string())
            }
        }
        Ok(errs)
    }
    fn check_stable_crates_only_expose_stable_crates(
        &self,
        package: Package<SmithyRsMetadata>,
        path: impl AsRef<Path>,
    ) -> Result<Vec<LintError>> {
        // [package.metadata.smithy-rs-release-tooling]
        if package
            .metadata
            .map(|meta| meta.smithy_rs_release_tooling.stable)
            == Some(true)
        {
            let name = package.name;
            Ok(self
                .check_external_types(path.as_ref().parent().unwrap().join("external-types.toml"))?
                .iter()
                // TODO(tooling): When tooling allows, specify this at the crate level. These
                // are gated in test-util
                .filter(|tpe| {
                    !(name == "aws-smithy-runtime"
                        && ["tower_service", "serde"].contains(&tpe.as_str()))
                })
                // TODO(tooling): When tooling allows, specify this at the crate level. These
                // are gated by the hyper-014 feature and carryover from relocating hyper-014.x
                // support from aws-smithy-runtime. hyper_util is only exposed as part of test_util trait impl
                .filter(|tpe| {
                    !(name == "aws-smithy-http-client"
                        && ["tower_service", "serde", "serde_core", "hyper_util"]
                            .contains(&tpe.as_str()))
                })
                .map(|crte| {
                    LintError::new(format!(
                        "stable crate {name} exposed {crte} which is unstable"
                    ))
                })
                .collect::<Vec<_>>())
        } else {
            Ok(vec![])
        }
    }
}

/// if the crate is stable, returns the name of the crate
fn crate_is_stable(path: impl AsRef<Path>) -> Option<String> {
    let parsed: Package<SmithyRsMetadata> = match package(path.as_ref()) {
        // if the package doesn't parse, someone else figured that out
        Err(_) => return None,
        // if there is something wrong, someone figured that out too
        Ok(Err(_errs)) => return None,
        Ok(Ok(pkg)) => pkg,
    };
    match parsed
        .metadata
        .map(|meta| meta.smithy_rs_release_tooling.stable)
    {
        Some(true) => Some(parsed.name),
        _ => None,
    }
}
