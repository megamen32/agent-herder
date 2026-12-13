use herder::adapters::{
    ahap_dispatch::{Profile, stdio},
    qoder_port::runtime::{METHODS, Qoder},
};
use std::{io, path::PathBuf};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cwd = std::env::var_os("QODER_CWD")
        .map(PathBuf::from)
        .unwrap_or(std::env::current_dir()?);
    let profile = std::env::var_os("QODER_DIR").map(PathBuf::from).unwrap_or(
        PathBuf::from(std::env::var_os("HOME").ok_or("HOME is missing")?).join(".qoder"),
    );
    let mut qoder = Qoder::new(
        std::env::var("QODER_BIN").unwrap_or("qodercli".into()),
        vec![],
        profile,
        cwd,
        std::env::var("HERDER_HOST_ID").unwrap_or("local".into()),
        std::env::var("QODER_MODEL").ok(),
    )?;
    let profile = Profile::new("qoder", METHODS).map_err(|_| "invalid Qoder profile")?;
    stdio::serve(&profile, io::stdin().lock(), io::stdout().lock(), |call| {
        qoder.invoke(call)
    })?;
    Ok(())
}
