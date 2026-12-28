use test_support::{CompileFailDependency, assert_compile_fail};

fn assert_generation_boundary(test_name: &str, expected: &[&str]) {
    let manifest_dir = test_support::repository_root().join("crates/tex-incr");
    let tex_exec_dir = manifest_dir.join("../tex-exec");
    let tex_state_dir = manifest_dir.join("../tex-state");
    let dependencies = [
        CompileFailDependency::path("tex-incr", &manifest_dir),
        CompileFailDependency::path("tex-exec", &tex_exec_dir),
        CompileFailDependency::path("tex-state", &tex_state_dir),
    ];
    assert_compile_fail(
        test_name,
        &manifest_dir.join(format!("tests/ui/{test_name}.rs")),
        &dependencies,
        expected,
    );
}

#[test]
fn incremental_session_cannot_outlive_its_reachability_store() {
    assert_generation_boundary(
        "reachability_store_outlive_forbidden",
        &["cannot return value referencing local variable `store`"],
    );
}

#[test]
fn detached_history_cannot_store_a_generation_owner() {
    assert_generation_boundary(
        "history_generation_owner_forbidden",
        &["struct `BoundaryRecord` has no field named `owner`"],
    );
}
