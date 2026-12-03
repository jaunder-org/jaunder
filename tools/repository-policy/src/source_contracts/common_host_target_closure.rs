//! Cargo-metadata gate for the host floor and CSR runtime closure.
//!
//! The rule is graph-based because source text cannot reveal Cargo's resolved
//! target and feature graph. The adapter roots metadata in a temporary package
//! that depends only on `csr`, avoiding feature unification from unrelated
//! workspace members.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, anyhow};
use serde::Deserialize;
use xshell::{Shell, cmd};

use host_tool::git;

const CSR_TARGET: &str = "wasm32-unknown-unknown";

#[derive(Clone, Debug)]
struct Graph {
    packages: BTreeMap<String, Package>,
    nodes: BTreeMap<String, Node>,
    root: String,
}

#[derive(Clone, Debug)]
struct Package {
    name: String,
    workspace: bool,
}

#[derive(Clone, Debug)]
struct Node {
    features: BTreeSet<String>,
    dependencies: Vec<Dependency>,
}

#[derive(Clone, Debug)]
struct Dependency {
    package: String,
    runtime: bool,
}

/// The first runtime workspace dependency of `package`, if any. A workspace
/// package without one is a leaf below the host floor: `host` depending on it
/// can neither cycle nor reach up into higher workspace abstractions.
fn upward_edge(graph: &Graph, package: &str) -> std::result::Result<Option<String>, String> {
    let node = graph
        .nodes
        .get(package)
        .ok_or_else(|| format!("Cargo metadata omitted resolve node `{package}`"))?;
    for dependency in node
        .dependencies
        .iter()
        .filter(|dependency| dependency.runtime)
    {
        let found = graph
            .packages
            .get(&dependency.package)
            .ok_or_else(|| format!("Cargo metadata omitted package `{}`", dependency.package))?;
        if found.workspace {
            return Ok(Some(found.name.clone()));
        }
    }
    Ok(None)
}

/// Evaluates the two target-resolved crate-boundary invariants.
///
/// The resolves are deliberately isolated: host-only feature activation must not
/// contaminate CSR's feature closure. The returned diagnostic contains the
/// direct host edge or complete CSR path that requires repair.
fn evaluate(host_graph: &Graph, csr: &Graph) -> std::result::Result<(), String> {
    let host = host_graph
        .nodes
        .get(&host_graph.root)
        .ok_or_else(|| "Cargo metadata omitted the `host` resolve node".to_owned())?;

    for dependency in host
        .dependencies
        .iter()
        .filter(|dependency| dependency.runtime)
    {
        let package = host_graph
            .packages
            .get(&dependency.package)
            .ok_or_else(|| format!("Cargo metadata omitted package `{}`", dependency.package))?;
        if !package.workspace || package.name == "common" {
            continue;
        }
        if let Some(upward) = upward_edge(host_graph, &dependency.package)? {
            return Err(format!(
                "host runtime workspace dependency violates the host floor: host -> {} -> \
                 {upward} (only `common` and workspace leaf crates)",
                package.name
            ));
        }
    }

    let mut queue = VecDeque::from([(csr.root.clone(), vec!["csr".to_owned()])]);
    let mut visited = BTreeSet::new();
    while let Some((package_id, path)) = queue.pop_front() {
        if !visited.insert(package_id.clone()) {
            continue;
        }
        let package = csr
            .packages
            .get(&package_id)
            .ok_or_else(|| format!("Cargo metadata omitted package `{package_id}`"))?;
        let node = csr
            .nodes
            .get(&package_id)
            .ok_or_else(|| format!("Cargo metadata omitted resolve node `{}`", package.name))?;

        if matches!(package.name.as_str(), "host" | "storage" | "server") {
            return Err(format!(
                "CSR wasm closure contains `{}` via {}",
                package.name,
                path.join(" -> ")
            ));
        }
        if package.name == "common" && node.features.contains("sqlx") {
            return Err(format!(
                "CSR wasm closure contains `common/sqlx` via {}/sqlx",
                path.join(" -> ")
            ));
        }

        for dependency in node
            .dependencies
            .iter()
            .filter(|dependency| dependency.runtime)
        {
            let next = csr.packages.get(&dependency.package).ok_or_else(|| {
                format!("Cargo metadata omitted package `{}`", dependency.package)
            })?;
            let mut next_path = path.clone();
            next_path.push(next.name.clone());
            queue.push_back((dependency.package.clone(), next_path));
        }
    }

    Ok(())
}

#[derive(Deserialize)]
struct CargoMetadata {
    packages: Vec<CargoPackage>,
    resolve: CargoResolve,
}

#[derive(Deserialize)]
struct CargoPackage {
    id: String,
    name: String,
    source: Option<String>,
}

#[derive(Deserialize)]
struct CargoResolve {
    nodes: Vec<CargoNode>,
}

#[derive(Deserialize)]
struct CargoNode {
    id: String,
    features: Vec<String>,
    deps: Vec<CargoDependency>,
}

#[derive(Deserialize)]
struct CargoDependency {
    pkg: String,
    dep_kinds: Vec<CargoDependencyKind>,
}

#[derive(Deserialize)]
struct CargoDependencyKind {
    kind: Option<String>,
}

/// Converts Cargo's structured metadata into the evaluator's target graph.
fn graph_from_metadata(metadata: CargoMetadata, root_name: &str) -> Result<Graph> {
    let mut root = None;
    let mut packages = BTreeMap::new();
    for package in metadata.packages {
        if package.name == root_name {
            root = Some(package.id.clone());
        }
        packages.insert(
            package.id,
            Package {
                name: package.name,
                workspace: package.source.is_none(),
            },
        );
    }
    let nodes = metadata
        .resolve
        .nodes
        .into_iter()
        .map(|node| {
            (
                node.id,
                Node {
                    features: node.features.into_iter().collect(),
                    dependencies: node
                        .deps
                        .into_iter()
                        .map(|dependency| Dependency {
                            package: dependency.pkg,
                            runtime: dependency.dep_kinds.iter().any(|kind| kind.kind.is_none()),
                        })
                        .collect(),
                },
            )
        })
        .collect();
    Ok(Graph {
        packages,
        nodes,
        root: root.with_context(|| format!("Cargo metadata omitted the `{root_name}` package"))?,
    })
}

/// Returns the root manifest's crates.io patch table, if it has one.
fn crates_io_patch_section(manifest: &str) -> Option<&str> {
    let mut offset = 0;
    let mut section_start = None;

    for line in manifest.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[')
            && let Some(start) = section_start
        {
            return Some(&manifest[start..offset]);
        }
        if trimmed == "[patch.crates-io]" {
            section_start = Some(offset);
        }
        offset += line.len();
    }

    section_start.map(|start| &manifest[start..])
}

/// Reads the root manifest's crates.io patches for an isolated metadata root.
fn root_crates_io_patch_section(root: &Path) -> Result<String> {
    let manifest =
        fs::read_to_string(root.join("Cargo.toml")).context("reading root Cargo.toml patches")?;
    Ok(crates_io_patch_section(&manifest)
        .unwrap_or_default()
        .to_owned())
}

/// Copies only the selected source tree, not adjacent archive/cache metadata.
fn copy_patch_source_tree(source: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_patch_source_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

/// Materializes an isolated package for a single product target's metadata.
fn prepare_metadata_root(root: &Path, directory: &Path, package: &str) -> Result<PathBuf> {
    let patches = root_crates_io_patch_section(root)?;
    // Relative patch paths resolve at the isolated manifest, unlike the absolute
    // product dependency below. Preserve the approved subset and parent notices.
    // Remove this projection with the temporary patch (docs/sqlx-sqlite-patch.md).
    let driver = "vendor/sqlx-sqlite-0.9.0";
    if patches.contains(&format!("path = \"{driver}\"")) {
        let projected = directory.join(driver);
        copy_patch_source_tree(&root.join(driver).join("src"), &projected.join("src"))
            .context("projecting local SQLx SQLite sources for metadata")?;
        for file in ["Cargo.toml", "LICENSE-MIT", "LICENSE-APACHE"] {
            fs::copy(root.join(driver).join(file), projected.join(file))
                .context("projecting local SQLx SQLite manifest and license pointers")?;
        }
        for license in ["LICENSE-MIT", "LICENSE-APACHE"] {
            fs::copy(
                root.join("vendor").join(license),
                directory.join("vendor").join(license),
            )
            .context("projecting SQLx parent license notices")?;
        }
    }
    let manifest = directory.join("Cargo.toml");
    let source = directory.join("src");
    fs::create_dir(&source).context("creating temporary metadata source directory")?;
    fs::write(source.join("lib.rs"), "pub fn graph_root() {}\n")
        .context("writing temporary metadata source")?;
    let package_path = serde_json::to_string(&root.join(package).to_string_lossy())
        .context("encoding package path for temporary manifest")?;
    // Keep checkout-local temporary packages out of the ancestor product workspace.
    fs::write(
        &manifest,
        format!(
            "[workspace]\n\
             [package]\nname = \"target-closure-root\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\
             [dependencies]\n{package} = {{ path = {package_path} }}\n{patches}"
        ),
    )
    .context("writing temporary metadata manifest")?;
    // Preserve product-selected versions while Cargo reconciles this isolated root.
    fs::copy(root.join("Cargo.lock"), directory.join("Cargo.lock"))
        .context("seeding temporary metadata root from product Cargo.lock")?;
    Ok(manifest)
}

/// Obtains metadata for one target root, avoiding feature unification between
/// the host floor and the exact CSR wasm closure.
fn load_graph(sh: &Shell, package: &str, target: Option<&str>) -> Result<Graph> {
    let root = git::toplevel(Path::new("."))?;
    let temporary = tempfile::tempdir().context("creating temporary metadata root")?;
    let manifest = prepare_metadata_root(Path::new(&root), temporary.path(), package)?;
    let manifest = manifest.to_string_lossy().into_owned();
    let mut command = cmd!(
        sh,
        "cargo metadata --format-version=1 --manifest-path {manifest}"
    );
    if let Some(target) = target {
        command = command.args(["--filter-platform", target]);
    }
    let json = command
        .read()
        .with_context(|| format!("resolving the {package} dependency graph with cargo metadata"))?;
    let metadata = serde_json::from_str(&json).context("parsing Cargo metadata JSON")?;
    graph_from_metadata(metadata, package)
}

/// Runs the repository-shape gate.
pub fn run() -> std::result::Result<Option<String>, String> {
    let shell = Shell::new().map_err(|error| error.to_string())?;
    load_graph(&shell, "host", None)
        .and_then(|host| {
            load_graph(&shell, "csr", Some(CSR_TARGET))
                .and_then(|csr| evaluate(&host, &csr).map_err(|error| anyhow!(error)))
        })
        .map_or_else(|error| Err(error.to_string()), |_| Ok(None))
}

#[cfg(test)]
mod tests {
    use super::{
        Dependency, Graph, Node, Package, crates_io_patch_section, evaluate, prepare_metadata_root,
    };
    use std::collections::{BTreeMap, BTreeSet};
    use std::fs;

    #[test]
    fn isolated_metadata_roots_reuse_product_lock_without_mutating_it() {
        let product = tempfile::tempdir().unwrap();
        fs::write(product.path().join("Cargo.toml"), "[workspace]\n").unwrap();
        let locked = b"# product-selected dependency versions\nversion = 4\n";
        fs::write(product.path().join("Cargo.lock"), locked).unwrap();

        for package in ["host", "csr"] {
            let isolated = tempfile::tempdir().unwrap();
            let manifest = prepare_metadata_root(product.path(), isolated.path(), package).unwrap();
            assert!(
                fs::read_to_string(manifest)
                    .unwrap()
                    .contains(&format!("{package} = {{ path = "))
            );
            let lock = isolated.path().join("Cargo.lock");
            assert_eq!(fs::read(&lock).unwrap(), locked);
            fs::write(lock, "# temporary Cargo reconciliation\n").unwrap();
            assert_eq!(fs::read(product.path().join("Cargo.lock")).unwrap(), locked);
        }
    }

    #[test]
    fn nested_metadata_root_is_independent_of_checkout_workspace() {
        let checkout = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .unwrap()
            .parent()
            .unwrap();
        let artifacts = checkout.join(".xtask/issue-1811");
        fs::create_dir_all(&artifacts).unwrap();
        let owned = tempfile::tempdir_in(&artifacts).unwrap();
        let product = owned.path().join("product");
        fs::create_dir_all(product.join("host/src")).unwrap();
        fs::write(
            product.join("Cargo.toml"),
            "[workspace]\nmembers = [\"host\"]\nresolver = \"3\"\n\
             [patch.crates-io]\nsqlx-sqlite = { path = \"vendor/sqlx-sqlite-0.9.0\" }\n",
        )
        .unwrap();
        fs::write(product.join("Cargo.lock"), "version = 4\n").unwrap();
        fs::write(
            product.join("host/Cargo.toml"),
            "[package]\nname = \"host\"\nversion = \"0.0.0\"\nedition = \"2024\"\n\
             [dependencies]\nsqlx-sqlite = \"0.0.0\"\n",
        )
        .unwrap();
        fs::write(product.join("host/src/lib.rs"), "").unwrap();
        let driver = product.join("vendor/sqlx-sqlite-0.9.0");
        fs::create_dir_all(driver.join("src/connection")).unwrap();
        fs::write(
            driver.join("Cargo.toml"),
            "[package]\nname = \"sqlx-sqlite\"\nversion = \"0.0.0\"\nedition = \"2024\"\n",
        )
        .unwrap();
        fs::write(driver.join("src/lib.rs"), "pub mod connection;\n").unwrap();
        fs::write(driver.join("src/connection/mod.rs"), "").unwrap();
        for license in ["LICENSE-MIT", "LICENSE-APACHE"] {
            fs::write(driver.join(license), format!("../{license}\n")).unwrap();
            fs::write(product.join("vendor").join(license), "upstream notice\n").unwrap();
        }
        for excluded in [
            "Cargo.lock",
            "Cargo.toml.orig",
            ".cargo-ok",
            ".cargo_vcs_info.json",
        ] {
            fs::write(driver.join(excluded), "excluded archive metadata\n").unwrap();
        }
        let isolated = tempfile::tempdir_in(owned.path()).unwrap();
        let manifest = prepare_metadata_root(&product, isolated.path(), "host").unwrap();
        let projected = isolated.path().join("vendor/sqlx-sqlite-0.9.0");
        for retained in [
            "Cargo.toml",
            "src/lib.rs",
            "src/connection/mod.rs",
            "LICENSE-MIT",
            "LICENSE-APACHE",
        ] {
            assert_eq!(
                fs::read(projected.join(retained)).unwrap(),
                fs::read(driver.join(retained)).unwrap()
            );
        }
        for license in ["LICENSE-MIT", "LICENSE-APACHE"] {
            assert_eq!(
                fs::read(isolated.path().join("vendor").join(license)).unwrap(),
                b"upstream notice\n"
            );
        }
        for excluded in [
            "Cargo.lock",
            "Cargo.toml.orig",
            ".cargo-ok",
            ".cargo_vcs_info.json",
        ] {
            assert!(!projected.join(excluded).exists());
        }

        // Cargo must accept the generated package beneath the real checkout workspace,
        // without resolving the product's full dependency graph for this regression.
        let output = std::process::Command::new("cargo")
            .args([
                "metadata",
                "--offline",
                "--format-version=1",
                "--manifest-path",
            ])
            .arg(manifest)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let metadata: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        assert_eq!(
            metadata["workspace_root"],
            isolated.path().to_str().unwrap()
        );
        assert_eq!(
            fs::read_to_string(product.join("Cargo.lock")).unwrap(),
            "version = 4\n"
        );
    }

    #[test]
    fn metadata_roots_require_the_product_lock() {
        let product = tempfile::tempdir().unwrap();
        fs::write(product.path().join("Cargo.toml"), "[workspace]\n").unwrap();
        let isolated = tempfile::tempdir().unwrap();
        let error = prepare_metadata_root(product.path(), isolated.path(), "host").unwrap_err();
        assert_eq!(
            error.to_string(),
            "seeding temporary metadata root from product Cargo.lock"
        );
        assert!(!isolated.path().join("Cargo.lock").exists());
    }

    #[test]
    fn extracts_all_crates_io_patch_entries() {
        let manifest = "\
[patch.crates-io]
first = { path = \"first\" }
second = { path = \"second\" }
";

        assert_eq!(crates_io_patch_section(manifest), Some(manifest));
    }

    #[test]
    fn stops_crates_io_patch_section_at_next_table() {
        let manifest = "\
[patch.crates-io]
first = { path = \"first\" }
[workspace]
members = [\"host\"]
";

        assert_eq!(
            crates_io_patch_section(manifest),
            Some(
                "\
[patch.crates-io]
first = { path = \"first\" }
"
            )
        );
    }

    #[test]
    fn returns_no_crates_io_patch_section_when_absent() {
        let manifest = "\
[workspace]
members = [\"host\"]
";

        assert_eq!(crates_io_patch_section(manifest), None);
    }

    fn graph(root: &str, edges: &[(&str, &str)], common_features: &[&str]) -> Graph {
        let packages = [
            ("csr", true),
            ("web", true),
            ("common", true),
            ("host", true),
            ("storage", true),
            ("server", true),
            ("macros", true),
            ("leaf", true),
            ("external", false),
        ]
        .into_iter()
        .map(|(name, workspace)| {
            (
                name.to_owned(),
                Package {
                    name: name.to_owned(),
                    workspace,
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
        let mut nodes: BTreeMap<_, Node> = packages
            .keys()
            .map(|name| {
                (
                    name.clone(),
                    Node {
                        features: BTreeSet::new(),
                        dependencies: Vec::new(),
                    },
                )
            })
            .collect();
        nodes.get_mut("common").unwrap().features = common_features
            .iter()
            .map(|feature| (*feature).to_owned())
            .collect();
        for (from, to) in edges {
            nodes.get_mut(*from).unwrap().dependencies.push(Dependency {
                package: (*to).to_owned(),
                runtime: true,
            });
        }
        Graph {
            packages,
            nodes,
            root: root.to_owned(),
        }
    }

    fn clean_host() -> Graph {
        graph(
            "host",
            &[("host", "common"), ("host", "macros"), ("host", "external")],
            &["sqlx"],
        )
    }

    fn clean_csr() -> Graph {
        let mut graph = graph("csr", &[("csr", "common"), ("csr", "external")], &[]);
        graph.packages.remove("host");
        graph.nodes.remove("host");
        graph
    }

    #[test]
    fn rejects_host_runtime_workspace_dependency_with_its_edge() {
        let host = graph("host", &[("host", "storage"), ("storage", "common")], &[]);
        let error =
            evaluate(&host, &clean_csr()).expect_err("host must remain the workspace floor");
        assert!(error.contains("host -> storage"));
    }

    #[test]
    fn permits_a_workspace_leaf_below_host() {
        let host = graph(
            "host",
            &[("host", "common"), ("host", "leaf"), ("leaf", "external")],
            &[],
        );
        evaluate(&host, &clean_csr()).expect("a leaf crate is below the host floor");
    }

    #[test]
    fn rejects_a_workspace_crate_that_depends_on_the_workspace() {
        for upward in ["common", "storage"] {
            let host = graph("host", &[("host", "leaf"), ("leaf", upward)], &[]);
            let error = evaluate(&host, &clean_csr())
                .expect_err("a crate with workspace dependencies is not below host");
            assert!(
                error.contains(&format!("host -> leaf -> {upward}")),
                "{error}"
            );
        }
    }

    #[test]
    fn a_leaf_may_have_non_runtime_workspace_dependencies() {
        let mut host = graph("host", &[("host", "leaf")], &[]);
        host.nodes
            .get_mut("leaf")
            .unwrap()
            .dependencies
            .push(Dependency {
                package: "common".to_owned(),
                runtime: false,
            });
        evaluate(&host, &clean_csr()).expect("a build- or dev-only edge does not climb");
    }

    #[test]
    fn reports_missing_leaf_metadata_as_an_omission() {
        let mut host = graph("host", &[("host", "leaf"), ("leaf", "external")], &[]);
        host.nodes.remove("leaf");
        let error = evaluate(&host, &clean_csr()).expect_err("missing node fails closed");
        assert!(error.contains("omitted resolve node `leaf`"), "{error}");
        let mut host = graph("host", &[("host", "leaf"), ("leaf", "external")], &[]);
        host.packages.remove("external");
        let error = evaluate(&host, &clean_csr()).expect_err("missing package fails closed");
        assert!(error.contains("omitted package `external`"), "{error}");
    }

    #[test]
    fn rejects_host_dependency_in_csr_closure_with_the_path() {
        let error = evaluate(
            &clean_host(),
            &graph("csr", &[("csr", "web"), ("web", "host")], &[]),
        )
        .expect_err("host cannot enter CSR");
        assert!(error.contains("csr -> web -> host"));
    }

    #[test]
    fn rejects_storage_dependency_in_csr_closure_with_the_path() {
        let error = evaluate(
            &clean_host(),
            &graph("csr", &[("csr", "web"), ("web", "storage")], &[]),
        )
        .expect_err("storage cannot enter CSR");
        assert!(error.contains("csr -> web -> storage"));
    }

    #[test]
    fn rejects_server_dependency_in_csr_closure_with_the_path() {
        let error = evaluate(
            &clean_host(),
            &graph("csr", &[("csr", "web"), ("web", "server")], &[]),
        )
        .expect_err("server cannot enter CSR");
        assert!(error.contains("csr -> web -> server"));
    }

    #[test]
    fn rejects_common_sqlx_in_csr_closure_with_the_path() {
        let error = evaluate(
            &clean_host(),
            &graph("csr", &[("csr", "common")], &["sqlx"]),
        )
        .expect_err("common/sqlx cannot enter CSR");
        assert!(error.contains("csr -> common/sqlx"));
    }

    #[test]
    fn permits_an_absent_host_in_csr_and_host_only_common_sqlx() {
        evaluate(&clean_host(), &clean_csr())
            .expect("host-only feature activation cannot contaminate the CSR closure");
    }
}
