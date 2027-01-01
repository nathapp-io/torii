//! The Kubernetes example: its manifests and its test script.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use torii::config::Config;

use super::repository_file;

/// The example's manifests, as the repository holds them.
fn example() -> String {
    repository_file("deploy/kubernetes/torii.yaml")
}

/// The config the example's ConfigMap holds, taken out of the manifest.
fn config_text() -> String {
    let yaml = example();
    let marker = "  torii.toml: |\n";
    let start = yaml
        .find(marker)
        .unwrap_or_else(|| panic!("no torii.toml in the ConfigMap:\n{yaml}"))
        + marker.len();
    let mut lines = Vec::new();
    for line in yaml[start..].lines() {
        if line.trim().is_empty() || line.starts_with("    ") {
            lines.push(line.strip_prefix("    ").unwrap_or(""));
        } else {
            break;
        }
    }
    lines.join("\n")
}

/// The script that runs the example.
fn test_script() -> String {
    repository_file("scripts/test-kubernetes.sh")
}

#[test]
fn kubernetes_example_config_has_the_stopping_waits() {
    let config = Config::parse(&config_text()).unwrap();

    assert_eq!(config.stop.wait, Duration::from_secs(10));
    assert_eq!(config.stop.finish, Duration::from_secs(3600));
    assert_eq!(config.listen.to_string(), "0.0.0.0:8060");
    assert!(
        config.providers.contains_key("example"),
        "{:?}",
        config.providers.keys().collect::<Vec<_>>()
    );
}

#[test]
fn kubernetes_example_holds_the_five_objects_and_no_secret() {
    let yaml = example();

    for kind in [
        "kind: ConfigMap",
        "kind: Deployment",
        "kind: Service",
        "kind: PodDisruptionBudget",
        "kind: NetworkPolicy",
    ] {
        assert_eq!(
            yaml.matches(kind).count(),
            1,
            "{kind} in the example:\n{yaml}"
        );
    }
    // The Secret is the operator's; no secret belongs in the example.
    assert!(!yaml.contains("kind: Secret"), "{yaml}");
    for name in [
        "TORII_CONFIG_FILE",
        "TORII_MASTER_KEY_FILE",
        "TORII_DATABASE_URL_FILE",
    ] {
        assert!(yaml.contains(&format!("name: {name}")), "{name}:\n{yaml}");
    }
    assert!(!yaml.contains("name: TORII_MASTER_KEY\n"), "{yaml}");
    assert!(!yaml.contains("name: TORII_DATABASE_URL\n"), "{yaml}");
    // The database is the operator's, so the example never lets its address and
    // password travel unencrypted; only the test's own copy does.
    assert!(
        !yaml.contains("name: TORII_DATABASE_ALLOW_PLAINTEXT"),
        "{yaml}"
    );
    assert!(
        test_script().contains("- name: TORII_DATABASE_ALLOW_PLAINTEXT"),
        "{}",
        test_script()
    );
}

/// The pod must not be ended for memory that its config lets it use.
#[test]
fn kubernetes_example_has_room_for_the_bodies_and_replies_it_keeps() {
    let yaml = example();
    let config = Config::parse(&config_text()).unwrap();

    let limits = yaml.split("limits:").nth(1).expect("no limits");
    let memory = limits.split("memory: ").nth(1).expect("no memory limit");
    let mebibytes: u64 = memory.split("Mi").next().unwrap().parse().unwrap();

    assert!(
        mebibytes << 20 >= config.load.body_memory + config.load.reply_memory() + (512 << 20),
        "{mebibytes} Mi"
    );
    assert!(yaml.contains("automountServiceAccountToken: false"));
}

#[test]
fn kubernetes_example_rolls_without_taking_a_pod_away() {
    let yaml = example();

    for line in [
        "replicas: 2",
        "type: RollingUpdate",
        "maxUnavailable: 0",
        "maxSurge: 1",
        "terminationGracePeriodSeconds: 3700",
    ] {
        assert!(yaml.contains(line), "{line} is not in:\n{yaml}");
    }
    // The PodDisruptionBudget keeps one instance.
    let budget = yaml.split("kind: PodDisruptionBudget").nth(1).unwrap();
    assert!(budget.contains("minAvailable: 1"), "{budget}");
    // Readiness asks /readyz and liveness /healthz.
    assert!(yaml.contains("path: /readyz"), "{yaml}");
    assert!(yaml.contains("path: /healthz"), "{yaml}");
    // `/healthz` waits for a free connection, so a pod that is only busy is
    // given minutes before it is killed with the streams it has.
    let liveness = yaml.split("livenessProbe:").nth(1).unwrap();
    let liveness = liveness.split("securityContext:").next().unwrap();
    for line in [
        "periodSeconds: 10",
        "timeoutSeconds: 5",
        "failureThreshold: 18",
    ] {
        assert!(liveness.contains(line), "{line} is not in:\n{liveness}");
    }
}

#[test]
fn kubernetes_example_keeps_the_files_and_the_home_as_described() {
    let yaml = example();

    for line in [
        "readOnlyRootFilesystem: true",
        "allowPrivilegeEscalation: false",
        "drop: [\"ALL\"]",
        "fsGroup: 65532",
        "defaultMode: 0440",
        "mountPath: /var/lib/torii",
        "emptyDir: {}",
        "readOnly: true",
        "configMap:",
        "secretName: torii",
    ] {
        assert!(yaml.contains(line), "{line} is not in:\n{yaml}");
    }
    // The emptyDir is mounted on /var/lib/torii, not on the home directory
    // itself, which torii makes and owns.
    assert!(!yaml.contains("mountPath: /var/lib/torii/home"), "{yaml}");
    assert!(!yaml.contains("name: TORII_HOME"), "{yaml}");
    // The ConfigMap holds torii.toml, which TORII_CONFIG_FILE names. It is
    // mounted as a directory, not through subPath: a subPath mount is never
    // updated, so `torii reload` could not take a change over.
    assert!(yaml.contains("torii.toml: |"), "{yaml}");
    assert!(
        yaml.contains("value: /etc/torii/config/torii.toml"),
        "{yaml}"
    );
    assert!(!yaml.contains("subPath"), "{yaml}");
}

#[test]
fn kubernetes_test_script_keeps_the_cluster_access_file_to_itself() {
    let script = test_script();

    assert!(
        script.contains("export KUBECONFIG=\"$work/kubeconfig\""),
        "{script}"
    );
    assert!(script.contains("--kubeconfig \"$kubeconfig\""), "{script}");
    // The operator's own kube config is never named, so it is never read or
    // changed.
    assert!(!script.contains(".kube/config"), "{script}");
}

#[test]
fn kubernetes_test_script_removes_what_it_made() {
    let script = test_script();

    assert!(script.contains("trap cleanup EXIT"), "{script}");
    assert!(
        script.contains("kind delete cluster --name \"$cluster\""),
        "{script}"
    );
    assert!(
        script.contains("docker image rm -f \"$image\" \"$next_image\" \"$broken_image\""),
        "{script}"
    );
}

#[test]
fn kubernetes_test_script_exits_one_naming_kind_when_kind_is_not_installed() {
    let dir = tempfile::TempDir::new().unwrap();
    let bin = dir.path().join("bin");
    fs::create_dir(&bin).unwrap();
    // Only what the script needs to reach its check for kind.
    for tool in ["bash", "dirname"] {
        let found = Command::new("sh")
            .arg("-c")
            .arg(format!("command -v {tool}"))
            .output()
            .unwrap();
        let path = String::from_utf8(found.stdout).unwrap();
        let path = path.trim();
        assert!(!path.is_empty(), "no {tool} on the PATH");
        symlink(path, bin.join(tool)).unwrap();
    }
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("scripts/test-kubernetes.sh");
    let ran = Command::new(&script).env("PATH", &bin).output().unwrap();

    assert_eq!(ran.status.code(), Some(1), "{:?}", ran.status);
    let stderr = String::from_utf8_lossy(&ran.stderr);
    assert!(stderr.contains("kind"), "{stderr}");
}
