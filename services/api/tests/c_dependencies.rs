//! C in the api's dependency graph (plan Task 10): `vt-api` must build into an Android APK with no
//! C toolchain beyond the two crates we accept, `ring` (rustls' crypto) and `libsqlite3-sys`
//! (bundled SQLite). Both build C through `cc`; `libsqlite3-sys` also build-depends on
//! `pkg-config` and `vcpkg`, which look for a system SQLite and go unused when it is bundled.
//! Nothing else may use these tools, and nothing may use `cmake` or `bindgen`: the rules of
//! `deny.toml`, checked here without cargo-deny.
//!
//! For each target the api ships on, `cargo metadata --filter-platform` gives the resolved graph.
//! The walk starts at `vt-api` and follows normal and build dependencies. Dev-dependencies are
//! test-only at any depth: a crate reached only through one is not shipped, and neither are its
//! own build dependencies, so the walk never enters it. The test fails when a shipped crate
//! depends directly on a C build tool it is not allowed, and when `openssl-sys`, `aws-lc-sys` or
//! `aws-lc-rs` is shipped at all, whoever pulls it in. Each failure names the target, the crate,
//! the tool and the shortest path from `vt-api`.
//!
//! The graph is cargo's resolve, which unifies optional dependencies across the workspace and the
//! dev-dependencies of its members: it may list a crate a release build leaves out (check with
//! `cargo tree -p vt-api -e normal,build --target <triple> -i <crate>`), and then the test is
//! stricter than the build.
//!
//! `cargo metadata` runs without `--offline`: with the crates already in the local registry it
//! does not touch the network, and on a fresh CI runner it downloads what a cross-target graph
//! needs (Windows-only crates on Linux, say).
//!
//! The checker's own tests feed it synthetic graphs, and the real Android graph with AWS-LC
//! injected, so a green run on the real graphs means the walk can see what it looks for.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::fmt;
use std::process::Command;

use serde_json::{Value, json};

/// The workspace root: the lockfile the api builds with lives there.
const WORKSPACE_MANIFEST: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../Cargo.toml");

/// Where the walk starts.
const ROOT: &str = "vt-api";

/// Crates whose job is to drive a C toolchain from a build script, each with the crates allowed
/// to depend on it (the wrappers of `deny.toml`).
const C_BUILD_TOOLS: [(&str, &[&str]); 5] = [
    ("cc", &["ring", "libsqlite3-sys"]),
    ("pkg-config", &["libsqlite3-sys"]),
    ("vcpkg", &["libsqlite3-sys"]),
    ("cmake", &[]),
    ("bindgen", &[]),
];

/// The two crates that build C: the walk must reach them, or their allowance is stale.
const C_WRAPPERS: [&str; 2] = ["ring", "libsqlite3-sys"];

/// Crates that build OpenSSL or AWS-LC from C: never shipped, whoever pulls them in.
const FORBIDDEN: [&str; 3] = ["openssl-sys", "aws-lc-sys", "aws-lc-rs"];

const LINUX: &str = "x86_64-unknown-linux-gnu";
const WINDOWS: &str = "x86_64-pc-windows-msvc";
const ANDROID: &str = "aarch64-linux-android";

/// `cargo metadata` for the workspace, filtered to the dependencies `target` builds.
fn metadata(target: &str) -> Value {
    let output = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--locked"])
        .args(["--filter-platform", target])
        .args(["--manifest-path", WORKSPACE_MANIFEST])
        .output()
        .expect("cargo runs");
    assert!(
        output.status.success(),
        "cargo metadata for {target} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    serde_json::from_slice(&output.stdout).expect("cargo metadata prints JSON")
}

/// `value[key]` as an array, or a panic naming the key.
fn array<'a>(value: &'a Value, key: &str) -> &'a [Value] {
    value[key]
        .as_array()
        .unwrap_or_else(|| panic!("`{key}` is not an array in the metadata"))
}

/// `value[key]` as a string, or a panic naming the key.
fn text<'a>(value: &'a Value, key: &str) -> &'a str {
    value[key]
        .as_str()
        .unwrap_or_else(|| panic!("`{key}` is not a string in the metadata"))
}

/// A dependency ships unless every kind it is declared with is `dev`: a normal kind (`null`) or
/// a `build` kind ships. An entry without kinds counts as shipped.
fn ships(dependency: &Value) -> bool {
    match dependency["dep_kinds"].as_array() {
        Some(kinds) if !kinds.is_empty() => kinds
            .iter()
            .any(|kind| kind["kind"].as_str() != Some("dev")),
        _ => true,
    }
}

/// The packages in `cargo metadata` and the edges between them that ship.
struct Graph<'a> {
    /// The id of `vt-api`.
    root: &'a str,
    /// Package names by id. A dependency's own `name` is the one used in code (renamed, dashes
    /// turned to underscores), so names always come from here.
    names: HashMap<&'a str, &'a str>,
    /// The ids each package depends on through normal or build dependencies.
    shipped: HashMap<&'a str, Vec<&'a str>>,
}

impl<'a> Graph<'a> {
    fn read(metadata: &'a Value) -> Self {
        let names: HashMap<&str, &str> = array(metadata, "packages")
            .iter()
            .map(|package| (text(package, "id"), text(package, "name")))
            .collect();
        let root = array(metadata, "workspace_members")
            .iter()
            .filter_map(Value::as_str)
            .find(|id| names.get(id) == Some(&ROOT))
            .unwrap_or_else(|| panic!("`{ROOT}` is not a workspace member"));
        let shipped = array(&metadata["resolve"], "nodes")
            .iter()
            .map(|node| {
                let dependencies = array(node, "deps")
                    .iter()
                    .filter(|dependency| ships(dependency))
                    .map(|dependency| text(dependency, "pkg"))
                    .collect();
                (text(node, "id"), dependencies)
            })
            .collect();
        Graph {
            root,
            names,
            shipped,
        }
    }

    fn name(&self, id: &str) -> &'a str {
        self.names
            .get(id)
            .copied()
            .unwrap_or_else(|| panic!("{id} is in the resolve but not among the packages"))
    }

    fn dependencies(&self, id: &str) -> &[&'a str] {
        self.shipped.get(id).map(Vec::as_slice).unwrap_or_default()
    }

    /// Every package `vt-api` ships, by id, with the shortest path to it: ids from `vt-api` to the
    /// package, both included.
    fn walk(&self) -> HashMap<&'a str, Vec<&'a str>> {
        let mut paths = HashMap::from([(self.root, vec![self.root])]);
        let mut queue = VecDeque::from([self.root]);
        while let Some(id) = queue.pop_front() {
            for &dependency in self.dependencies(id) {
                if !paths.contains_key(dependency) {
                    let mut path = paths[id].clone();
                    path.push(dependency);
                    paths.insert(dependency, path);
                    queue.push_back(dependency);
                }
            }
        }
        paths
    }

    /// The names of the packages `vt-api` ships.
    fn shipped_names(&self) -> BTreeSet<&'a str> {
        self.walk().keys().map(|id| self.name(id)).collect()
    }
}

/// A shipped crate that builds C where it should not.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
struct Finding {
    /// The crate at fault.
    krate: String,
    /// The C build tool it depends on, or `None` when the crate itself is forbidden.
    tool: Option<String>,
    /// Package names from `vt-api` to the crate, both included.
    path: Vec<String>,
}

impl fmt::Display for Finding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.tool {
            Some(tool) => write!(
                formatter,
                "`{}` depends on the C build tool `{tool}`",
                self.krate
            )?,
            None => write!(
                formatter,
                "`{}` is shipped, and it builds OpenSSL or AWS-LC from C",
                self.krate
            )?,
        }
        write!(formatter, "; path: {}", self.path.join(" -> "))
    }
}

/// What the graph in `metadata` ships against the rules, sorted.
fn findings(metadata: &Value) -> Vec<Finding> {
    let graph = Graph::read(metadata);
    let mut findings = BTreeSet::new();
    for (id, path) in graph.walk() {
        let krate = graph.name(id);
        let path: Vec<String> = path
            .iter()
            .map(|step| graph.name(step).to_owned())
            .collect();
        if FORBIDDEN.contains(&krate) {
            findings.insert(Finding {
                krate: krate.to_owned(),
                tool: None,
                path: path.clone(),
            });
        }
        for dependency in graph.dependencies(id) {
            let tool = graph.name(dependency);
            let barred = C_BUILD_TOOLS
                .iter()
                .any(|(name, wrappers)| *name == tool && !wrappers.contains(&krate));
            if barred {
                findings.insert(Finding {
                    krate: krate.to_owned(),
                    tool: Some(tool.to_owned()),
                    path: path.clone(),
                });
            }
        }
    }
    findings.into_iter().collect()
}

/// The failure message: the target, then one line per finding.
fn report(target: &str, findings: &[Finding]) -> String {
    let lines: Vec<String> = findings
        .iter()
        .map(|finding| format!("  - {finding}"))
        .collect();
    format!(
        "on {target}, C gets into `{ROOT}` beyond what `ring` and `libsqlite3-sys` may build:\n{}",
        lines.join("\n")
    )
}

/// The real graph for `target`: the walk reaches what it should, and nothing breaks the rules.
fn assert_c_stays_in_the_wrappers(target: &str) {
    let metadata = metadata(target);
    let shipped = Graph::read(&metadata).shipped_names();
    for wrapper in C_WRAPPERS {
        assert!(
            shipped.contains(wrapper),
            "on {target}, `{ROOT}` no longer ships `{wrapper}`: if that is on purpose, drop its \
             allowance here and in deny.toml"
        );
    }
    assert!(
        shipped.contains("cc"),
        "on {target}, the walk does not reach `cc`, the wrappers' build dependency: it no longer \
         follows build dependencies"
    );
    let findings = findings(&metadata);
    assert!(findings.is_empty(), "{}", report(target, &findings));
}

#[test]
fn on_linux_only_ring_and_libsqlite3_sys_build_c() {
    assert_c_stays_in_the_wrappers(LINUX);
}

#[test]
fn on_windows_only_ring_and_libsqlite3_sys_build_c() {
    assert_c_stays_in_the_wrappers(WINDOWS);
}

#[test]
fn on_android_only_ring_and_libsqlite3_sys_build_c() {
    assert_c_stays_in_the_wrappers(ANDROID);
}

// The checker itself, on graphs built by hand.

/// Dependency kinds as `cargo metadata` writes them: `null` for normal, `"build"`, `"dev"`.
const NORMAL: &[Option<&str>] = &[None];
const BUILD: &[Option<&str>] = &[Some("build")];
const DEV: &[Option<&str>] = &[Some("dev")];

/// An edge of a synthetic graph: from, to, and the kinds it is declared with.
type Edge<'a> = (&'a str, &'a str, &'a [Option<&'a str>]);

/// The id cargo gives a package: a path one for `vt-api`, a crates.io one otherwise.
fn id(name: &str) -> String {
    if name == ROOT {
        format!("path+file:///workspace/services/api#{name}@0.2.0")
    } else {
        format!("registry+https://github.com/rust-lang/crates.io-index#{name}@1.0.0")
    }
}

/// A `deps` entry as `cargo metadata` writes it: `name` is the one used in code, `pkg` the id.
fn entry(name: &str, pkg: &str, kinds: &[Option<&str>]) -> Value {
    let kinds: Vec<Value> = kinds
        .iter()
        .map(|kind| json!({ "kind": kind, "target": null }))
        .collect();
    json!({ "name": name, "pkg": pkg, "dep_kinds": kinds })
}

/// The `deps` entry of a synthetic graph's edge to `to`, named as cargo names it in code.
fn dependency(to: &str, kinds: &[Option<&str>]) -> Value {
    entry(&to.replace('-', "_"), &id(to), kinds)
}

/// A package entry, with the fields the checker reads and a few it does not.
fn package(name: &str, version: &str, id: &str) -> Value {
    json!({ "name": name, "version": version, "id": id, "source": null, "dependencies": [] })
}

/// A resolve node with these `deps` entries.
fn node(id: &str, deps: &[Value]) -> Value {
    let ids: Vec<Value> = deps.iter().map(|entry| entry["pkg"].clone()).collect();
    json!({ "id": id, "dependencies": ids, "deps": deps, "features": [] })
}

/// A `cargo metadata` document with `vt-api` as its only member and these edges.
fn synthetic(edges: &[Edge<'_>]) -> Value {
    let mut names = BTreeSet::from([ROOT]);
    for &(from, to, _) in edges {
        names.insert(from);
        names.insert(to);
    }
    let packages: Vec<Value> = names
        .iter()
        .map(|name| package(name, "1.0.0", &id(name)))
        .collect();
    let nodes: Vec<Value> = names
        .iter()
        .map(|name| {
            let deps: Vec<Value> = edges
                .iter()
                .filter(|(from, ..)| from == name)
                .map(|&(_, to, kinds)| dependency(to, kinds))
                .collect();
            node(&id(name), &deps)
        })
        .collect();
    json!({
        "packages": packages,
        "workspace_members": [id(ROOT)],
        "resolve": { "nodes": nodes, "root": null },
        "version": 1,
    })
}

fn path(names: &[&str]) -> Vec<String> {
    names.iter().map(|&name| name.to_owned()).collect()
}

/// The crate at the end of `path_to_krate` depends on `tool`.
fn uses(tool: &str, path_to_krate: &[&str]) -> Finding {
    Finding {
        tool: Some(tool.to_owned()),
        ..forbidden(path_to_krate)
    }
}

/// The crate at the end of `path_to_krate` is shipped and forbidden.
fn forbidden(path_to_krate: &[&str]) -> Finding {
    let krate = *path_to_krate.last().expect("a path");
    Finding {
        krate: krate.to_owned(),
        tool: None,
        path: path(path_to_krate),
    }
}

#[test]
fn the_checker_names_the_crate_the_tool_and_the_path() {
    let metadata = synthetic(&[
        ("vt-api", "foo", NORMAL),
        ("foo", "bar", NORMAL),
        ("bar", "cc", BUILD),
    ]);

    let found = findings(&metadata);

    assert_eq!(found, [uses("cc", &["vt-api", "foo", "bar"])]);
    let report = report(ANDROID, &found);
    assert!(report.contains("on aarch64-linux-android,"), "{report}");
    assert!(
        report.contains("`bar` depends on the C build tool `cc`; path: vt-api -> foo -> bar"),
        "{report}"
    );
}

#[test]
fn the_checker_knows_every_c_build_tool() {
    let metadata = synthetic(&[
        ("vt-api", "a", NORMAL),
        ("vt-api", "b", NORMAL),
        ("vt-api", "c", NORMAL),
        ("vt-api", "d", NORMAL),
        ("vt-api", "e", NORMAL),
        ("a", "cc", BUILD),
        ("b", "cmake", BUILD),
        ("c", "bindgen", BUILD),
        ("d", "pkg-config", BUILD),
        ("e", "vcpkg", BUILD),
    ]);

    assert_eq!(
        findings(&metadata),
        [
            uses("cc", &["vt-api", "a"]),
            uses("cmake", &["vt-api", "b"]),
            uses("bindgen", &["vt-api", "c"]),
            uses("pkg-config", &["vt-api", "d"]),
            uses("vcpkg", &["vt-api", "e"]),
        ]
    );
}

#[test]
fn the_checker_accepts_ring_and_libsqlite3_sys() {
    let metadata = synthetic(&[
        ("vt-api", "rustls", NORMAL),
        ("rustls", "ring", NORMAL),
        ("ring", "cc", BUILD),
        ("vt-api", "rusqlite", NORMAL),
        ("rusqlite", "libsqlite3-sys", NORMAL),
        ("libsqlite3-sys", "cc", BUILD),
        ("libsqlite3-sys", "pkg-config", BUILD),
        ("libsqlite3-sys", "vcpkg", BUILD),
    ]);

    assert_eq!(findings(&metadata), []);
}

#[test]
fn the_wrappers_may_use_only_the_tools_they_are_allowed() {
    let metadata = synthetic(&[
        ("vt-api", "ring", NORMAL),
        ("ring", "pkg-config", BUILD),
        ("ring", "cmake", BUILD),
        ("vt-api", "libsqlite3-sys", NORMAL),
        ("libsqlite3-sys", "bindgen", BUILD),
        ("libsqlite3-sys", "cmake", BUILD),
    ]);

    assert_eq!(
        findings(&metadata),
        [
            uses("bindgen", &["vt-api", "libsqlite3-sys"]),
            uses("cmake", &["vt-api", "libsqlite3-sys"]),
            uses("cmake", &["vt-api", "ring"]),
            uses("pkg-config", &["vt-api", "ring"]),
        ]
    );
}

#[test]
fn the_checker_follows_build_dependencies() {
    let metadata = synthetic(&[
        ("vt-api", "helper", BUILD),
        ("helper", "inner", NORMAL),
        ("inner", "cmake", NORMAL),
    ]);

    assert_eq!(
        findings(&metadata),
        [uses("cmake", &["vt-api", "helper", "inner"])]
    );
}

#[test]
fn the_checker_skips_dev_dependencies_at_every_level() {
    let metadata = synthetic(&[
        // vt-api's own dev-dependencies, their dependencies and their build dependencies.
        ("vt-api", "testcontainers", DEV),
        ("testcontainers", "bollard", NORMAL),
        ("bollard", "cc", BUILD),
        ("testcontainers", "cmake", BUILD),
        ("vt-api", "openssl-sys", DEV),
        // A shipped crate's dev-dependencies.
        ("vt-api", "foo", NORMAL),
        ("foo", "cc", DEV),
        ("foo", "aws-lc-rs", DEV),
    ]);

    assert_eq!(findings(&metadata), []);
}

#[test]
fn a_dependency_that_is_also_a_dev_dependency_ships() {
    let metadata = synthetic(&[
        ("vt-api", "tokio", &[None, Some("dev")]),
        ("tokio", "cc", &[Some("dev"), Some("build")]),
    ]);

    assert_eq!(findings(&metadata), [uses("cc", &["vt-api", "tokio"])]);
}

#[test]
fn the_checker_forbids_openssl_and_aws_lc_wherever_they_hang() {
    let metadata = synthetic(&[
        ("vt-api", "reqwest", NORMAL),
        ("reqwest", "native-tls", NORMAL),
        ("native-tls", "openssl-sys", NORMAL),
        ("vt-api", "rustls", NORMAL),
        ("rustls", "aws-lc-rs", NORMAL),
        ("aws-lc-rs", "aws-lc-sys", NORMAL),
    ]);

    assert_eq!(
        findings(&metadata),
        [
            forbidden(&["vt-api", "rustls", "aws-lc-rs"]),
            forbidden(&["vt-api", "rustls", "aws-lc-rs", "aws-lc-sys"]),
            forbidden(&["vt-api", "reqwest", "native-tls", "openssl-sys"]),
        ]
    );
}

#[test]
fn an_accepted_wrapper_does_not_make_openssl_acceptable() {
    // `rusqlite` with `bundled-sqlcipher-vendored-openssl`.
    let metadata = synthetic(&[
        ("vt-api", "rusqlite", NORMAL),
        ("rusqlite", "libsqlite3-sys", NORMAL),
        ("libsqlite3-sys", "openssl-sys", NORMAL),
        ("libsqlite3-sys", "cc", BUILD),
    ]);

    assert_eq!(
        findings(&metadata),
        [forbidden(&[
            "vt-api",
            "rusqlite",
            "libsqlite3-sys",
            "openssl-sys"
        ])]
    );
}

#[test]
fn the_checker_reads_package_names_not_the_names_in_code() {
    let mut metadata = synthetic(&[("vt-api", "foo", NORMAL), ("foo", "cc", BUILD)]);
    // `foo` renames `cc` in its Cargo.toml: `c-compiler = { package = "cc", ... }`.
    let foo = id("foo");
    let renamed = array_mut(&mut metadata["resolve"], "nodes")
        .iter_mut()
        .find(|node| node["id"] == foo.as_str())
        .expect("foo's node");
    renamed["deps"][0]["name"] = json!("c_compiler");

    assert_eq!(findings(&metadata), [uses("cc", &["vt-api", "foo"])]);
}

/// `value[key]` as a mutable array.
fn array_mut<'a>(value: &'a mut Value, key: &str) -> &'a mut Vec<Value> {
    value[key]
        .as_array_mut()
        .unwrap_or_else(|| panic!("`{key}` is not an array in the metadata"))
}

/// The id of the package named `name` in real metadata.
fn real_id(metadata: &Value, name: &str) -> String {
    let package = array(metadata, "packages")
        .iter()
        .find(|package| package["name"] == name)
        .unwrap_or_else(|| panic!("`{name}` is not in the metadata"));
    text(package, "id").to_owned()
}

/// The plan's RED check, kept: rustls switched to its default provider (`aws-lc-rs`) on the real
/// Android graph. The checker must name `aws-lc-rs` and `aws-lc-sys`, and the C build tools
/// `aws-lc-sys` and `cmake` use, each with its path from `vt-api`.
#[test]
fn the_real_android_graph_fails_once_aws_lc_is_in_it() {
    let mut metadata = metadata(ANDROID);
    let before = findings(&metadata);
    let rustls = real_id(&metadata, "rustls");
    let cc = real_id(&metadata, "cc");
    let aws_lc_rs = "registry+https://github.com/rust-lang/crates.io-index#aws-lc-rs@1.15.2";
    let aws_lc_sys = "registry+https://github.com/rust-lang/crates.io-index#aws-lc-sys@0.37.0";
    let cmake = "registry+https://github.com/rust-lang/crates.io-index#cmake@0.1.57";

    let packages = array_mut(&mut metadata, "packages");
    packages.push(package("aws-lc-rs", "1.15.2", aws_lc_rs));
    packages.push(package("aws-lc-sys", "0.37.0", aws_lc_sys));
    packages.push(package("cmake", "0.1.57", cmake));
    let nodes = array_mut(&mut metadata["resolve"], "nodes");
    nodes.push(node(aws_lc_rs, &[entry("aws_lc_sys", aws_lc_sys, NORMAL)]));
    nodes.push(node(
        aws_lc_sys,
        &[entry("cc", &cc, BUILD), entry("cmake", cmake, BUILD)],
    ));
    nodes.push(node(cmake, &[entry("cc", &cc, NORMAL)]));
    let rustls_node = nodes
        .iter_mut()
        .find(|node| node["id"] == rustls.as_str())
        .expect("rustls's node");
    array_mut(rustls_node, "deps").push(entry("aws_lc_rs", aws_lc_rs, NORMAL));
    array_mut(rustls_node, "dependencies").push(json!(aws_lc_rs));

    let after = findings(&metadata);
    let new: Vec<Finding> = after
        .iter()
        .filter(|finding| !before.contains(finding))
        .cloned()
        .collect();

    let to_sys = ["vt-api", "rustls", "aws-lc-rs", "aws-lc-sys"];
    assert_eq!(
        new,
        [
            forbidden(&["vt-api", "rustls", "aws-lc-rs"]),
            forbidden(&to_sys),
            uses("cc", &to_sys),
            uses("cmake", &to_sys),
            uses(
                "cc",
                &["vt-api", "rustls", "aws-lc-rs", "aws-lc-sys", "cmake"]
            ),
        ]
    );
    let report = report(ANDROID, &after);
    assert!(report.contains("on aarch64-linux-android,"), "{report}");
    assert!(
        report.contains(
            "`aws-lc-sys` depends on the C build tool `cmake`; \
             path: vt-api -> rustls -> aws-lc-rs -> aws-lc-sys"
        ),
        "{report}"
    );
}
