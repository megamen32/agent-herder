use herder::adapters::codex::{ahap_projection, connection::CodexInstance};

fn main() -> std::io::Result<()> {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let [exe, home, cwd, host, instance] = args.as_slice() else {
        return Err(std::io::Error::other(
            "expected EXECUTABLE CODEX_HOME CWD HOST INSTANCE",
        ));
    };
    ahap_projection::serve(
        CodexInstance {
            executable: exe.into(),
            code_home: home.into(),
            cwd: cwd.into(),
            instance_id: instance.clone(),
            socket_path: None,
        },
        host,
    )
}
