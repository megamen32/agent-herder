pub(super) struct Temp(pub(super) PathBuf);

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

pub(super) fn setup(mode: &str) -> (Temp, AhapOpenCode) {
    setup_with_policy(mode, "opencode", SendMode::Start, "sesABC").unwrap()
}
