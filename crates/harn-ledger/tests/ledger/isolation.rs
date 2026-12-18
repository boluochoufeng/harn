//! Account home isolation, Unix permission hardening, and symlink rejection tests.

use std::fs;

use harn_ledger::{ACCOUNTS_DIR_NAME, AccountHomes, LedgerError};
use harn_protocol::HomeIsolation;

use crate::common::*;

#[test]
fn isolated_home_creation_sets_private_permissions_and_preserves_host_codex_dir() {
    let sandbox = TempDir::new("isolation");
    let fake_host_codex = sandbox.path().join("host-codex");
    fs::create_dir_all(&fake_host_codex).unwrap();
    let sentinel_file = fake_host_codex.join("config.toml");
    fs::write(&sentinel_file, "model = \"host-model\"\n").unwrap();
    let before_meta = fs::metadata(&sentinel_file).unwrap();

    let data_dir = sandbox.path().join("harn-data");
    let homes = AccountHomes::from_data_dir(&data_dir);
    assert_eq!(homes.accounts_root(), data_dir.join(ACCOUNTS_DIR_NAME));

    let acct_a = instance_id("codex-acct-a");
    assert_eq!(
        homes
            .prepare_isolation(&HomeIsolation::HostDefault, &acct_a)
            .unwrap(),
        None
    );
    assert!(!homes.accounts_root().exists());
    let home = homes
        .prepare_isolation(&HomeIsolation::Managed, &acct_a)
        .unwrap()
        .unwrap();
    assert_eq!(home, data_dir.join("accounts").join("codex-acct-a"));
    assert!(home.is_dir());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;

        let root_mode = fs::metadata(homes.accounts_root())
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        let acct_mode = fs::metadata(&home).unwrap().permissions().mode() & 0o777;
        assert_eq!(root_mode, 0o700, "accounts root must be 0o700");
        assert_eq!(acct_mode, 0o700, "account home must be 0o700");

        fs::set_permissions(&home, fs::Permissions::from_mode(0o755)).unwrap();
        homes.ensure_home_dir(&acct_a).unwrap();
        let tightened = fs::metadata(&home).unwrap().permissions().mode() & 0o777;
        assert_eq!(tightened, 0o700);
    }

    let after_meta = fs::metadata(&sentinel_file).unwrap();
    assert_eq!(before_meta.len(), after_meta.len());
    assert_eq!(
        fs::read_to_string(&sentinel_file).unwrap(),
        "model = \"host-model\"\n"
    );
}

#[test]
fn rejects_traversal_hidden_and_unsafe_instance_ids() {
    let sandbox = TempDir::new("unsafe-ids");
    let homes = AccountHomes::from_data_dir(sandbox.path());

    for bad in [
        ".",
        "..",
        "../escape",
        "a/b",
        "a\\b",
        ".hidden",
        "acct with spaces",
        "acct:colon",
    ] {
        let id = instance_id(bad);
        let err = homes.ensure_home_dir(&id).unwrap_err();
        assert!(
            matches!(err, LedgerError::InvalidInstanceId { .. }),
            "expected InvalidInstanceId for `{bad}`, got {err:?}"
        );
    }

    let too_long = instance_id(&"a".repeat(129));
    assert!(matches!(
        homes.ensure_home_dir(&too_long).unwrap_err(),
        LedgerError::InvalidInstanceId { .. }
    ));

    let empty_root = AccountHomes::new("");
    let ok_id = instance_id("valid-1");
    assert!(matches!(
        empty_root.resolve_home_dir(&ok_id).unwrap_err(),
        LedgerError::UnsafePath { .. }
    ));
}

#[test]
fn rejects_non_directory_and_symlink_account_targets() {
    let sandbox = TempDir::new("symlinks");
    let homes = AccountHomes::from_data_dir(sandbox.path());
    fs::create_dir_all(homes.accounts_root()).unwrap();

    let file_acct = instance_id("occupied-by-file");
    fs::write(homes.accounts_root().join("occupied-by-file"), "not a dir").unwrap();
    assert!(matches!(
        homes.ensure_home_dir(&file_acct).unwrap_err(),
        LedgerError::UnsafePath { .. }
    ));

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let outside = sandbox.path().join("outside-target");
        fs::create_dir_all(&outside).unwrap();

        let sym_acct = instance_id("symlinked-acct");
        symlink(&outside, homes.accounts_root().join("symlinked-acct")).unwrap();
        assert!(matches!(
            homes.ensure_home_dir(&sym_acct).unwrap_err(),
            LedgerError::UnsafePath { .. }
        ));

        let linked_root = sandbox.path().join("linked-root");
        symlink(&outside, &linked_root).unwrap();
        let bad_homes = AccountHomes::new(&linked_root);
        assert!(matches!(
            bad_homes
                .ensure_home_dir(&instance_id("valid-acct"))
                .unwrap_err(),
            LedgerError::UnsafePath { .. }
        ));
    }
}

#[test]
fn remove_home_dir_deletes_managed_dir_is_idempotent_and_rejects_symlinks() {
    let sandbox = TempDir::new("remove-home");
    let homes = AccountHomes::from_data_dir(sandbox.path());
    let acct = instance_id("codex-remove");

    // Removing before the accounts root or target exists is a no-op.
    homes.remove_home_dir(&acct).unwrap();

    let dir = homes.ensure_home_dir(&acct).unwrap();
    fs::write(dir.join("auth.json"), "{}").unwrap();
    homes.remove_home_dir(&acct).unwrap();
    assert!(!dir.exists());
    homes.remove_home_dir(&acct).unwrap();

    let file_acct = instance_id("file-target");
    let file_path = homes.accounts_root().join("file-target");
    fs::write(&file_path, "keep").unwrap();
    assert!(matches!(
        homes.remove_home_dir(&file_acct).unwrap_err(),
        LedgerError::UnsafePath { .. }
    ));
    assert!(file_path.exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::symlink;

        let outside = sandbox.path().join("outside");
        fs::create_dir_all(&outside).unwrap();
        let sentinel = outside.join("keep.txt");
        fs::write(&sentinel, "do not delete").unwrap();

        let sym_acct = instance_id("sym-target");
        symlink(&outside, homes.accounts_root().join("sym-target")).unwrap();
        assert!(matches!(
            homes.remove_home_dir(&sym_acct).unwrap_err(),
            LedgerError::UnsafePath { .. }
        ));
        assert!(sentinel.exists());
    }
}
