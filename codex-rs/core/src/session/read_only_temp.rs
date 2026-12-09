use crate::config::Constrained;
use crate::config::types::SandboxReadOnlyConfig;
use crate::protocol::SandboxPolicy;
use crate::protocol::canonical_tmpdir;
use codex_utils_absolute_path::AbsolutePathBuf;
use std::path::Path;
use tempfile::TempDir;

const TEMP_SUBDIR_PREFIX: &str = "codex-readonly-";

#[derive(Clone, Default)]
pub(super) struct ReadOnlyTempRoots {
    scratch: Option<AbsolutePathBuf>,
    pub(super) tmpdir: Option<AbsolutePathBuf>,
}

impl ReadOnlyTempRoots {
    pub(super) fn extend_policy(&self, policy: &mut SandboxPolicy) {
        if let SandboxPolicy::ReadOnly {
            temp_writable_roots,
        } = policy
        {
            for root in self.scratch.iter().chain(&self.tmpdir) {
                if !temp_writable_roots.contains(root) {
                    temp_writable_roots.push(root.clone());
                }
            }
        }
    }
}

pub(super) fn materialize_read_only_temp_writable_roots(
    sandbox_policy: &mut Constrained<SandboxPolicy>,
    config: &SandboxReadOnlyConfig,
) -> (ReadOnlyTempRoots, Vec<String>) {
    let tmpdir = std::env::var_os("TMPDIR");
    materialize(
        sandbox_policy,
        config,
        Path::new("/tmp"),
        tmpdir.as_deref().map(Path::new),
    )
}

fn materialize(
    sandbox_policy: &mut Constrained<SandboxPolicy>,
    config: &SandboxReadOnlyConfig,
    slash_tmp: &Path,
    tmpdir: Option<&Path>,
) -> (ReadOnlyTempRoots, Vec<String>) {
    let mut roots = ReadOnlyTempRoots::default();
    let mut warnings = Vec::new();

    let mut scratch = None;
    if config.writeable_slash_tmp_subdir {
        match create_scratch_dir(slash_tmp) {
            Ok((dir, root)) => {
                roots.scratch = Some(root);
                scratch = Some(dir);
            }
            Err(err) => warnings.push(format!(
                "sandbox_read_only.writeable_slash_tmp_subdir: Could not create a writable /tmp subdirectory: {err}"
            )),
        }
    }

    if config.writeable_tmpdir_env_var {
        if let Some(root) = tmpdir.and_then(canonical_tmpdir) {
            roots.tmpdir = Some(root);
        } else {
            warnings.push(
                "sandbox_read_only.writeable_tmpdir_env_var: TMPDIR must name an existing absolute directory other than a filesystem root."
                    .to_string(),
            );
        }
    }

    if roots.scratch.is_some() || roots.tmpdir.is_some() {
        let mut policy = sandbox_policy.get().clone();
        roots.extend_policy(&mut policy);
        match sandbox_policy.set(policy) {
            Ok(()) => {
                if let Some(dir) = scratch {
                    let _ = dir.keep();
                }
            }
            Err(err) => {
                warnings.push(format!(
                    "Failed to enable read-only temp writable roots because the sandbox policy was rejected: {err}"
                ));
                roots = ReadOnlyTempRoots::default();
            }
        }
    }
    (roots, warnings)
}

fn create_scratch_dir(parent: &Path) -> std::io::Result<(TempDir, AbsolutePathBuf)> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(TEMP_SUBDIR_PREFIX);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    let dir = builder.tempdir_in(parent)?;
    let root = AbsolutePathBuf::from_absolute_path(dir.path().canonicalize()?)?;
    Ok((dir, root))
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn materializes_short_scratch_path_and_whole_tmpdir() -> anyhow::Result<()> {
        let slash_tmp = TempDir::new()?;
        let tmpdir = TempDir::new()?;
        let mut policy = Constrained::allow_any(SandboxPolicy::new_read_only_policy());

        let (configured_roots, warnings) = materialize(
            &mut policy,
            &SandboxReadOnlyConfig {
                writeable_slash_tmp_subdir: true,
                writeable_tmpdir_env_var: true,
            },
            slash_tmp.path(),
            Some(tmpdir.path()),
        );

        assert!(warnings.is_empty(), "{warnings:?}");
        let roots = policy.get().get_writable_roots_with_cwd(slash_tmp.path());
        let [scratch, tmpdir_root] = roots.as_slice() else {
            panic!("expected two writable roots, got {roots:?}");
        };
        assert_eq!(configured_roots.scratch.as_ref(), Some(&scratch.root));
        assert_eq!(configured_roots.tmpdir.as_ref(), Some(&tmpdir_root.root));
        let scratch = scratch.root.as_path();
        assert!(scratch.is_dir());
        assert_eq!(
            scratch.parent(),
            Some(slash_tmp.path().canonicalize()?.as_path())
        );
        assert!(
            scratch
                .file_name()
                .and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix(TEMP_SUBDIR_PREFIX))
                .is_some_and(|suffix| suffix.len() == 6)
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(scratch.metadata()?.permissions().mode() & 0o777, 0o700);
        }
        assert_eq!(
            &tmpdir_root.root,
            &AbsolutePathBuf::from_absolute_path(tmpdir.path().canonicalize()?)?
        );
        Ok(())
    }

    #[test]
    fn unusable_tmpdir_does_not_add_a_writable_root() -> anyhow::Result<()> {
        let parent = TempDir::new()?;
        let nonexistent = parent.path().join("missing");
        for tmpdir in [
            None,
            Some(Path::new("")),
            Some(Path::new("relative/tmp")),
            Some(&nonexistent),
        ] {
            let original = SandboxPolicy::new_read_only_policy();
            let mut policy = Constrained::allow_any(original.clone());
            let (roots, warnings) = materialize(
                &mut policy,
                &SandboxReadOnlyConfig {
                    writeable_tmpdir_env_var: true,
                    ..Default::default()
                },
                parent.path(),
                tmpdir,
            );
            assert!(roots.scratch.is_none() && roots.tmpdir.is_none());
            assert_eq!(warnings.len(), 1);
            assert_eq!(policy.get(), &original);
        }
        Ok(())
    }
}
