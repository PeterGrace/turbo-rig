use std::os::unix::fs::PermissionsExt;

#[test]
fn log_file_is_owner_only_even_when_it_pre_existed() {
    let dir = tempfile::tempdir().unwrap();
    let log = turbo_rig::logging::log_path(dir.path());
    std::fs::create_dir_all(log.parent().unwrap()).unwrap();
    std::fs::write(&log, "old").unwrap();
    std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o644)).unwrap();
    turbo_rig::logging::init_private_log(dir.path()).unwrap();
    assert_eq!(
        std::fs::metadata(&log).unwrap().permissions().mode() & 0o777,
        0o600
    );
}
