//! Pure: how an AHAP runner is started. Both the start and the planner use these arguments.
use std::path::PathBuf;

/// The process herder starts for one owner.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Launch {
    pub executable: PathBuf,
    pub args: Vec<String>,
}

/// The facts of a profile that decide the runner arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerSpec {
    pub harness: String,
    pub node: String,
    pub instance: String,
    /// The AHAP script, when the profile names one.
    pub script: Option<String>,
    /// Literal argv of a direct AHAP executable.
    pub direct: Option<Vec<String>>,
    /// The runner declares a writer lease: it starts with no arguments.
    pub lease_writer: bool,
    /// The profile names a runner that herder starts with the standard arguments.
    pub has_runner: bool,
}

/// Pure: the arguments of the runner. The script wins, then the lease, then the standard set.
pub fn runner_args(spec: &RunnerSpec) -> Result<Vec<String>, &'static str> {
    if let Some(script) = &spec.script {
        return Ok(vec![script.clone()]);
    }
    if let Some(args) = &spec.direct {
        return Ok(args.clone());
    }
    if spec.lease_writer {
        return Ok(Vec::new());
    }
    if spec.has_runner {
        return Ok(vec![
            "--harness".into(),
            spec.harness.clone(),
            "--node".into(),
            spec.node.clone(),
            "--instance".into(),
            spec.instance.clone(),
        ]);
    }
    Err("missing trusted AHAP runner")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(script: Option<&str>, lease_writer: bool, has_runner: bool) -> RunnerSpec {
        RunnerSpec {
            harness: "chatgpt".into(),
            node: "n1".into(),
            instance: "i1".into(),
            script: script.map(str::to_owned),
            direct: None,
            lease_writer,
            has_runner,
        }
    }

    #[test]
    fn table() {
        let standard = vec!["--harness", "chatgpt", "--node", "n1", "--instance", "i1"];
        let cases: Vec<(&str, RunnerSpec, Result<Vec<String>, &'static str>)> = vec![
            ("script", spec(Some("/s/a.py"), false, true), Ok(vec!["/s/a.py".into()])),
            ("script beats lease", spec(Some("/s/a.py"), true, true), Ok(vec!["/s/a.py".into()])),
            ("lease", spec(None, true, true), Ok(vec![])),
            ("standard", spec(None, false, true), Ok(standard.iter().map(|s| s.to_string()).collect())),
            ("direct", RunnerSpec { direct: Some(vec!["child".into(), "two words".into()]), ..spec(None, false, true) }, Ok(vec!["child".into(), "two words".into()])),
            ("nothing", spec(None, false, false), Err("missing trusted AHAP runner")),
        ];
        for (name, input, want) in cases {
            assert_eq!(runner_args(&input), want, "{name}");
        }
    }
}
