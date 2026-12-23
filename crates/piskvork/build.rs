use std::process::Command;

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn main() {
    println!("cargo::rerun-if-env-changed=TENGEN_RELEASE_TAG");
    let version = env!("CARGO_PKG_VERSION");
    if let Ok(tag) = std::env::var("TENGEN_RELEASE_TAG") {
        assert_eq!(tag, format!("v{version}"), "release tag must match the binary version");
        println!("cargo::rustc-env=TENGEN_VERSION={version}");
        return;
    }

    // HEAD changes on checkout, while a normal commit updates the branch ref.
    // Ask Git for both paths so linked worktrees also pick up new commits.
    let mut suffix = String::from("+dev");
    // A source archive may have been unpacked in an unrelated Git repository.
    if std::path::Path::new("../../.git").exists()
        && let Some(sha) = git(&["rev-parse", "--verify", "HEAD"])
    {
        if let Some(head) = git(&["rev-parse", "--git-path", "HEAD"]) {
            println!("cargo::rerun-if-changed={head}");
        }
        if let Some(branch) = git(&["symbolic-ref", "-q", "HEAD"])
            && let Some(path) = git(&["rev-parse", "--git-path", &branch])
        {
            println!("cargo::rerun-if-changed={path}");
        }
        suffix.push('.');
        suffix.push_str(&sha[..12]);
    }
    println!("cargo::rustc-env=TENGEN_VERSION={version}{suffix}");
}
