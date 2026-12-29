#[cfg(any(target_os="linux", target_os="macos"))]
#[path="unix.rs"]
mod unix;

#[cfg(any(target_os="linux",target_os="macos"))]
fn main() -> Result<(), Box<dyn std::error::Error>> { unix::main() }

#[cfg(windows)]
fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut args = std::env::args_os().skip(1);
    let protected = std::path::PathBuf::from(args.next().ok_or("protected home required")?);
    if args.next().is_some() { return Err("unexpected bootstrap arguments".into()); }
    let seed = herder::store::bootstrap_windows_owner(&protected)?;
    println!("{seed}");
    Ok(())
}

#[cfg(not(any(target_os="linux",target_os="macos",windows)))]
fn main() -> Result<(), &'static str> { Err("unsupported native owner bootstrap platform") }
