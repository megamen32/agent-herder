use std::collections::BTreeMap;
use std::fmt::Write as FmtWrite;
use std::io::{self, Read};
use std::process::ExitCode;

#[derive(Debug)]
struct Row {
    harness: String,
    model: String,
    passed: bool,
    seconds: f64,
    prompt: Option<f64>,
    cached: Option<f64>,
    output: Option<f64>,
    calls: Option<f64>,
    ended: String,
    code: Option<i128>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum CompletionKind {
    Exit,
    Timeout,
    Cap,
    Nonzero,
    Unknown,
}

fn completion_kind(row: &Row) -> CompletionKind {
    match row.ended.as_str() {
        "timeout" => CompletionKind::Timeout,
        "cap" => CompletionKind::Cap,
        "exit" => match row.code {
            Some(0) => CompletionKind::Exit,
            Some(_) => CompletionKind::Nonzero,
            None => CompletionKind::Unknown,
        },
        _ => CompletionKind::Unknown,
    }
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_hex(value: &str, line: usize, field: &str) -> Result<String, String> {
    let bytes = value.as_bytes();
    if bytes.len() % 2 != 0 {
        return Err(format!("line {line}: {field} has an odd-length hex value"));
    }
    let mut decoded = Vec::with_capacity(bytes.len() / 2);
    for pair in bytes.chunks_exact(2) {
        let high = hex_digit(pair[0])
            .ok_or_else(|| format!("line {line}: {field} contains non-hex text"))?;
        let low = hex_digit(pair[1])
            .ok_or_else(|| format!("line {line}: {field} contains non-hex text"))?;
        decoded.push((high << 4) | low);
    }
    String::from_utf8(decoded).map_err(|_| format!("line {line}: {field} is not UTF-8"))
}

fn number(value: &str, line: usize, field: &str) -> Result<f64, String> {
    value
        .parse::<f64>()
        .map_err(|_| format!("line {line}: {field} is not a number"))
}

fn optional_number(value: &str, line: usize, field: &str) -> Result<Option<f64>, String> {
    if value.is_empty() {
        Ok(None)
    } else {
        number(value, line, field).map(Some)
    }
}

fn parse_rows(input: &str) -> Result<Vec<Row>, String> {
    let mut rows = Vec::new();
    for (index, line) in input.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        let line_number = index + 1;
        let fields: Vec<&str> = line.split('\t').collect();
        if fields.len() != 10 {
            return Err(format!(
                "line {line_number}: expected 10 tab-separated fields, got {}",
                fields.len()
            ));
        }
        let passed = match fields[2] {
            "0" => false,
            "1" => true,
            _ => return Err(format!("line {line_number}: passed must be 0 or 1")),
        };
        let code = if fields[9].is_empty() {
            None
        } else {
            Some(
                fields[9]
                    .parse::<i128>()
                    .map_err(|_| format!("line {line_number}: code is not an integer"))?,
            )
        };
        rows.push(Row {
            harness: decode_hex(fields[0], line_number, "harness")?,
            model: decode_hex(fields[1], line_number, "model")?,
            passed,
            seconds: number(fields[3], line_number, "seconds")?,
            prompt: optional_number(fields[4], line_number, "prompt")?,
            cached: optional_number(fields[5], line_number, "cached")?,
            output: optional_number(fields[6], line_number, "output")?,
            calls: optional_number(fields[7], line_number, "calls")?,
            ended: decode_hex(fields[8], line_number, "ended")?,
            code,
        });
    }
    Ok(rows)
}

fn mean(rows: &[&Row], value: impl Fn(&Row) -> f64) -> f64 {
    if rows.is_empty() {
        return 0.0;
    }
    rows.iter().map(|row| value(row)).sum::<f64>() / rows.len() as f64
}

fn summary(rows: &[Row]) -> String {
    let mut groups: BTreeMap<(String, String), Vec<&Row>> = BTreeMap::new();
    for row in rows {
        groups
            .entry((row.harness.clone(), row.model.clone()))
            .or_default()
            .push(row);
    }

    let mut output = format!(
        "{:<16}{:<14}{:>8}{:>7}{:>9}{:>10}{:>8}{:>7} {:>9} {:>7} {:>5} {:>7} {:>7}",
        "harness",
        "model",
        "passed",
        "sec",
        "prompt",
        "uncached",
        "output",
        "calls",
        "clean",
        "timeout",
        "cap",
        "nonzero",
        "unknown"
    );
    for ((harness, model), group) in groups {
        let passed = group.iter().filter(|row| row.passed).count();
        let mut clean = 0;
        let mut timeouts = 0;
        let mut caps = 0;
        let mut nonzero = 0;
        let mut unknown = 0;
        for row in &group {
            match completion_kind(row) {
                CompletionKind::Exit => {
                    if row.passed {
                        clean += 1;
                    }
                }
                CompletionKind::Timeout => timeouts += 1,
                CompletionKind::Cap => caps += 1,
                CompletionKind::Nonzero => nonzero += 1,
                CompletionKind::Unknown => unknown += 1,
            }
        }

        let known: Vec<&Row> = group
            .iter()
            .copied()
            .filter(|row| row.prompt.map_or(false, |prompt| prompt != 0.0))
            .collect();
        let seconds = mean(&group, |row| row.seconds);
        let prompt = mean(&known, |row| row.prompt.unwrap_or(0.0));
        let uncached = mean(&known, |row| {
            row.prompt.unwrap_or(0.0) - row.cached.unwrap_or(0.0)
        });
        let output_mean = mean(&known, |row| row.output.unwrap_or(0.0));
        let calls_mean = mean(&known, |row| row.calls.unwrap_or(0.0));
        let passed = format!("{passed}/{}", group.len());
        let clean = format!("{clean}/{}", group.len());
        write!(
            &mut output,
            "\n{harness:16}{model:14}{passed:>8}{seconds:7.0}{prompt:9.0}{uncached:10.0}{output_mean:8.0}{calls_mean:7.1} {clean:>9} {timeouts:7} {caps:5} {nonzero:7} {unknown:7}"
        )
        .expect("writing to a String cannot fail");
    }
    output
}

fn main() -> ExitCode {
    let mut input = String::new();
    if let Err(error) = io::stdin().read_to_string(&mut input) {
        eprintln!("could not read benchmark rows: {error}");
        return ExitCode::from(2);
    }
    match parse_rows(&input) {
        Ok(rows) => {
            println!("{}", summary(&rows));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("could not summarize benchmark rows: {error}");
            ExitCode::from(2)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(
        harness: &str,
        model: &str,
        passed: bool,
        seconds: f64,
        prompt: Option<f64>,
        cached: Option<f64>,
        output: Option<f64>,
        calls: Option<f64>,
        ended: &str,
        code: Option<i128>,
    ) -> Row {
        Row {
            harness: harness.to_owned(),
            model: model.to_owned(),
            passed,
            seconds,
            prompt,
            cached,
            output,
            calls,
            ended: ended.to_owned(),
            code,
        }
    }

    #[test]
    fn completion_needs_explicit_termination_evidence() {
        let cases = [
            ("timeout", None, CompletionKind::Timeout),
            ("cap", Some(1), CompletionKind::Cap),
            ("exit", Some(0), CompletionKind::Exit),
            ("exit", Some(1), CompletionKind::Nonzero),
            ("exit", None, CompletionKind::Unknown),
            ("", Some(0), CompletionKind::Unknown),
        ];
        for (ended, code, expected) in cases {
            let item = row(
                "fastagent",
                "m",
                true,
                1.0,
                None,
                None,
                None,
                None,
                ended,
                code,
            );
            assert_eq!(completion_kind(&item), expected, "{ended:?}, {code:?}");
        }
    }

    #[test]
    fn summary_separates_judge_passes_from_clean_completion() {
        let base = |ended, code, passed| {
            row(
                "fastagent",
                "glm-fixture",
                passed,
                10.0,
                None,
                None,
                None,
                None,
                ended,
                code,
            )
        };
        let rows = vec![
            base("exit", Some(0), true),
            base("exit", Some(1), true),
            base("timeout", None, true),
            base("cap", Some(1), true),
            base("", None, true),
            base("exit", Some(0), false),
        ];
        let report = summary(&rows);
        let line = report.lines().nth(1).expect("group summary");
        assert_eq!(
            line.split_whitespace().collect::<Vec<_>>(),
            [
                "fastagent",
                "glm-fixture",
                "5/6",
                "10",
                "0",
                "0",
                "0",
                "0.0",
                "1/6",
                "1",
                "1",
                "1",
                "1"
            ]
        );
    }

    #[test]
    fn legacy_rows_stay_unknown_and_keep_observed_means() {
        let rows = vec![
            row(
                "fastagent",
                "m",
                true,
                10.0,
                Some(100.0),
                Some(80.0),
                Some(4.0),
                Some(2.0),
                "",
                None,
            ),
            row(
                "fastagent",
                "m",
                false,
                10.0,
                None,
                None,
                None,
                None,
                "",
                None,
            ),
        ];
        let line = summary(&rows)
            .lines()
            .nth(1)
            .expect("group summary")
            .to_owned();
        assert_eq!(
            line.split_whitespace().collect::<Vec<_>>(),
            [
                "fastagent",
                "m",
                "1/2",
                "10",
                "100",
                "20",
                "4",
                "2.0",
                "0/2",
                "0",
                "0",
                "0",
                "2"
            ]
        );
    }

    #[test]
    fn parses_encoded_rows_and_rejects_malformed_input() {
        let rows = parse_rows("e29wZW5jb2Rl\tZ2xtLXg=\t1\t3.5\t10\t2\t4\t1\tZXhpdA\t0");
        assert!(rows.is_err(), "wire fields use hex, not base64");
        let rows = parse_rows("6f70656e636f6465\t676c6d2dceb2\t1\t3.5\t10\t2\t4\t1\t65786974\t0")
            .expect("valid encoded row");
        assert_eq!(rows[0].harness, "opencode");
        assert_eq!(rows[0].model, "glm-β");
        assert_eq!(completion_kind(&rows[0]), CompletionKind::Exit);
        assert!(parse_rows("00	00	1").is_err());
    }
}
