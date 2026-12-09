use std::io::ErrorKind;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;

use codex_apply_patch::ApplyPatchAction;
use codex_apply_patch::ApplyPatchFileChange;
use codex_utils_absolute_path::AbsolutePathBuf;

use crate::exec::SandboxType;
use crate::util::resolve_path;

use crate::protocol::AskForApproval;
use crate::protocol::SandboxPolicy;
use crate::protocol::WritableRoot;
use codex_protocol::config_types::WindowsSandboxLevel;

#[derive(Debug, PartialEq)]
pub enum SafetyCheck {
    AutoApprove {
        sandbox_type: SandboxType,
        user_explicitly_approved: bool,
    },
    AskUser,
    Reject {
        reason: String,
    },
}

pub fn assess_patch_safety(
    action: &ApplyPatchAction,
    policy: AskForApproval,
    sandbox_policy: &SandboxPolicy,
    cwd: &Path,
    windows_sandbox_level: WindowsSandboxLevel,
) -> SafetyCheck {
    if action.is_empty() {
        return SafetyCheck::Reject {
            reason: "empty patch".to_string(),
        };
    }

    match policy {
        AskForApproval::OnFailure | AskForApproval::Never | AskForApproval::OnRequest => {
            // Continue to see if this can be auto-approved.
        }
        // TODO(ragona): I'm not sure this is actually correct? I believe in this case
        // we want to continue to the writable paths check before asking the user.
        AskForApproval::UnlessTrusted => {
            return SafetyCheck::AskUser;
        }
    }

    // Even though the patch appears to be constrained to writable paths, it is
    // possible that paths in the patch are hard links to files outside the
    // writable roots, so we should still run `apply_patch` in a sandbox in that case.
    if is_write_patch_constrained_to_writable_paths(action, sandbox_policy, cwd)
        || policy == AskForApproval::OnFailure
    {
        if matches!(
            sandbox_policy,
            SandboxPolicy::DangerFullAccess | SandboxPolicy::ExternalSandbox { .. }
        ) {
            // DangerFullAccess is intended to bypass sandboxing entirely.
            SafetyCheck::AutoApprove {
                sandbox_type: SandboxType::None,
                user_explicitly_approved: false,
            }
        } else {
            // Only auto‑approve when we can actually enforce a sandbox. Otherwise
            // fall back to asking the user because the patch may touch arbitrary
            // paths outside the project.
            match get_platform_sandbox(windows_sandbox_level != WindowsSandboxLevel::Disabled) {
                Some(sandbox_type) => SafetyCheck::AutoApprove {
                    sandbox_type,
                    user_explicitly_approved: false,
                },
                None => SafetyCheck::AskUser,
            }
        }
    } else if policy == AskForApproval::Never {
        SafetyCheck::Reject {
            reason: "writing outside of the project; rejected by user approval settings"
                .to_string(),
        }
    } else {
        SafetyCheck::AskUser
    }
}

pub fn get_platform_sandbox(windows_sandbox_enabled: bool) -> Option<SandboxType> {
    if cfg!(target_os = "macos") {
        Some(SandboxType::MacosSeatbelt)
    } else if cfg!(target_os = "linux") {
        Some(SandboxType::LinuxSeccomp)
    } else if cfg!(target_os = "windows") {
        if windows_sandbox_enabled {
            Some(SandboxType::WindowsRestrictedToken)
        } else {
            None
        }
    } else {
        None
    }
}

fn is_write_patch_constrained_to_writable_paths(
    action: &ApplyPatchAction,
    sandbox_policy: &SandboxPolicy,
    cwd: &Path,
) -> bool {
    let writable_roots = match sandbox_policy {
        SandboxPolicy::DangerFullAccess | SandboxPolicy::ExternalSandbox { .. } => {
            return true;
        }
        SandboxPolicy::ReadOnly { .. } | SandboxPolicy::WorkspaceWrite { .. } => {
            sandbox_policy.get_writable_roots_with_cwd(cwd)
        }
    };
    let resolve_all_roots = matches!(sandbox_policy, SandboxPolicy::ReadOnly { .. });
    let resolve_slash_tmp = cfg!(unix)
        && matches!(
            sandbox_policy,
            SandboxPolicy::WorkspaceWrite {
                exclude_slash_tmp: false,
                ..
            }
        );
    let tmpdir = sandbox_policy.workspace_write_tmpdir();
    patch_is_within_writable_roots(action, cwd, writable_roots, |root| {
        resolve_all_roots
            || Some(&root.root) == tmpdir.as_ref()
            || (resolve_slash_tmp && root.root.as_path() == Path::new("/tmp"))
    })
}

fn patch_is_within_writable_roots(
    action: &ApplyPatchAction,
    cwd: &Path,
    writable_roots: Vec<WritableRoot>,
    resolve_root: impl Fn(&WritableRoot) -> bool,
) -> bool {
    let (resolved_roots, lexical_roots): (Vec<_>, Vec<_>) =
        writable_roots.into_iter().partition(resolve_root);
    let resolved_roots: Vec<_> = resolved_roots
        .into_iter()
        .filter_map(canonical_writable_root)
        .collect();
    // Normalize a path by removing `.` and resolving `..` without touching the
    // filesystem (works even if the file does not exist).
    fn normalize(path: &Path) -> PathBuf {
        let mut out = PathBuf::new();
        for comp in path.components() {
            match comp {
                Component::ParentDir => {
                    out.pop();
                }
                Component::CurDir => { /* skip */ }
                other => out.push(other.as_os_str()),
            }
        }
        out
    }

    // Resolve aliases only for roots that need them, including the implicit
    // TMPDIR, which macOS tools may report under either /var or /private/var.
    let is_path_writable = |p: &PathBuf| {
        let abs = resolve_path(cwd, p);
        if !lexical_roots.is_empty() {
            let path = normalize(&abs);
            if lexical_roots
                .iter()
                .any(|root| root.is_path_writable(&path))
            {
                return true;
            }
        }
        !resolved_roots.is_empty()
            && canonical_patch_path(&abs).is_some_and(|path| {
                let path = normalize(&path);
                resolved_roots
                    .iter()
                    .any(|root| root.is_path_writable(&path))
            })
    };

    for (path, change) in action.changes() {
        match change {
            ApplyPatchFileChange::Add { .. } | ApplyPatchFileChange::Delete { .. } => {
                if !is_path_writable(path) {
                    return false;
                }
            }
            ApplyPatchFileChange::Update { move_path, .. } => {
                if !is_path_writable(path) {
                    return false;
                }
                if let Some(dest) = move_path
                    && !is_path_writable(dest)
                {
                    return false;
                }
            }
        }
    }

    true
}

fn canonical_writable_root(root: WritableRoot) -> Option<WritableRoot> {
    fn resolve(path: AbsolutePathBuf) -> Option<AbsolutePathBuf> {
        AbsolutePathBuf::from_absolute_path(canonical_patch_path(path.as_path())?).ok()
    }

    Some(WritableRoot {
        root: resolve(root.root)?,
        read_only_subpaths: root
            .read_only_subpaths
            .into_iter()
            .map(resolve)
            .collect::<Option<_>>()?,
    })
}

// Seatbelt checks resolved paths. A patch can create files and intermediate directories
// that do not exist yet, so resolve the longest existing prefix.
fn canonical_patch_path(path: &Path) -> Option<PathBuf> {
    for ancestor in path.ancestors() {
        match ancestor.canonicalize() {
            Ok(base) => return Some(base.join(path.strip_prefix(ancestor).ok()?)),
            Err(err) if err.kind() == ErrorKind::NotFound => {}
            Err(_) => return None,
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn test_writable_roots_constraint() {
        // Use a temporary directory as our workspace to avoid touching
        // the real current working directory.
        let tmp = TempDir::new().unwrap();
        let cwd = tmp.path().to_path_buf();
        let parent = cwd.parent().unwrap().to_path_buf();

        // Helper to build a single‑entry patch that adds a file at `p`.
        let make_add_change = |p: PathBuf| ApplyPatchAction::new_add_for_test(&p, "".to_string());

        let add_inside = make_add_change(cwd.join("inner.txt"));
        let add_outside = make_add_change(parent.join("outside.txt"));

        // Policy limited to the workspace only; exclude system temp roots so
        // only `cwd` is writable by default.
        let policy_workspace_only = SandboxPolicy::WorkspaceWrite {
            writable_roots: vec![],
            network_access: false,
            exclude_tmpdir_env_var: true,
            exclude_slash_tmp: true,
        };

        assert!(is_write_patch_constrained_to_writable_paths(
            &add_inside,
            &policy_workspace_only,
            &cwd,
        ));

        assert!(!is_write_patch_constrained_to_writable_paths(
            &add_outside,
            &policy_workspace_only,
            &cwd,
        ));

        // With the parent dir explicitly added as a writable root, the
        // outside write should be permitted.
        let policy_with_parent = SandboxPolicy::WorkspaceWrite {
            writable_roots: vec![AbsolutePathBuf::try_from(parent).unwrap()],
            network_access: false,
            exclude_tmpdir_env_var: true,
            exclude_slash_tmp: true,
        };
        assert!(is_write_patch_constrained_to_writable_paths(
            &add_outside,
            &policy_with_parent,
            &cwd,
        ));
    }

    #[test]
    fn external_sandbox_auto_approves_in_on_request() {
        let tmp = TempDir::new().unwrap();
        let cwd = tmp.path().to_path_buf();
        let add_inside = ApplyPatchAction::new_add_for_test(&cwd.join("inner.txt"), "".to_string());

        let policy = SandboxPolicy::ExternalSandbox {
            network_access: codex_protocol::protocol::NetworkAccess::Enabled,
        };

        assert_eq!(
            assess_patch_safety(
                &add_inside,
                AskForApproval::OnRequest,
                &policy,
                &cwd,
                WindowsSandboxLevel::Disabled
            ),
            SafetyCheck::AutoApprove {
                sandbox_type: SandboxType::None,
                user_explicitly_approved: false,
            }
        );
    }

    #[cfg(unix)]
    #[test]
    fn read_only_patch_checks_resolved_temp_paths() -> anyhow::Result<()> {
        let tmp = TempDir::new()?;
        let canonical = tmp.path().join("temp");
        let alias = tmp.path().join("alias");
        let sibling = tmp.path().join("temp-sibling");
        std::fs::create_dir(&canonical)?;
        std::fs::create_dir(&sibling)?;
        std::os::unix::fs::symlink(&canonical, &alias)?;
        std::os::unix::fs::symlink(&sibling, canonical.join("outside"))?;
        let root = AbsolutePathBuf::from_absolute_path(canonical.canonicalize()?)?;
        let policy = SandboxPolicy::read_only_with_temp_writable_roots(vec![root]);
        let is_writable = |path: &Path| {
            let action = ApplyPatchAction::new_add_for_test(path, String::new());
            is_write_patch_constrained_to_writable_paths(&action, &policy, tmp.path())
        };
        assert!(is_writable(&canonical.join("nested/file")));
        assert!(is_writable(&alias.join("nested/file")));
        assert!(!is_writable(&sibling.join("file")));
        assert!(!is_writable(&alias.join("outside/file")));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn workspace_patch_resolves_tmpdir_and_its_protected_subpaths() -> anyhow::Result<()> {
        let tmp = TempDir::new()?;
        let cwd = tmp.path().join("workspace");
        let physical = tmp.path().join("temp");
        let alias = tmp.path().join("alias");
        let sibling = tmp.path().join("sibling");
        std::fs::create_dir(&cwd)?;
        std::fs::create_dir(&sibling)?;
        std::fs::create_dir_all(physical.join(".codex"))?;
        std::os::unix::fs::symlink(&physical, &alias)?;
        std::os::unix::fs::symlink(&sibling, physical.join("outside"))?;
        let tmpdir = AbsolutePathBuf::from_absolute_path(&alias)?;
        // Select the fixture root as TMPDIR without changing the process environment.
        let policy = SandboxPolicy::WorkspaceWrite {
            writable_roots: vec![tmpdir.clone()],
            network_access: false,
            exclude_tmpdir_env_var: true,
            exclude_slash_tmp: true,
        };
        let is_writable = |path: &Path| {
            let action = ApplyPatchAction::new_add_for_test(path, String::new());
            patch_is_within_writable_roots(
                &action,
                &cwd,
                policy.get_writable_roots_with_cwd(&cwd),
                |root| root.root == tmpdir,
            )
        };

        for spelling in [alias, physical.canonicalize()?] {
            assert!(is_writable(&spelling.join("nested/file")));
            assert!(!is_writable(&spelling.join(".codex/config.toml")));
            assert!(!is_writable(&spelling.join("outside/file")));
        }
        assert!(is_writable(&cwd.join("file")));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn implicit_temp_access_does_not_override_checkout_patch_protections() -> anyhow::Result<()> {
        let policy = SandboxPolicy::new_workspace_write_policy();
        let tmpdir = policy.workspace_write_tmpdir();
        let parent = TempDir::new_in(tmpdir.as_ref().map_or(Path::new("/tmp"), |p| p.as_path()))?;
        let workspace = parent.path().join("checkout");
        for dir in [".git", ".codex"] {
            std::fs::create_dir_all(workspace.join(dir))?;
        }
        let is_writable = |path: &Path| {
            let action = ApplyPatchAction::new_add_for_test(path, String::new());
            is_write_patch_constrained_to_writable_paths(&action, &policy, &workspace)
        };
        assert!(is_writable(&parent.path().join("scratch")));
        for root in [&workspace, &workspace.canonicalize()?] {
            assert!(is_writable(&root.join("file")));
            assert!(!is_writable(&root.join(".git/config")));
            assert!(!is_writable(&root.join(".codex/config.toml")));
        }
        Ok(())
    }
}
