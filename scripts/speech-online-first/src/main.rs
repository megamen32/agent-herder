use reqwest::blocking::{Client, multipart};
use serde::{Deserialize, Serialize};
use std::error::Error;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const GROQ: &str = "https://api.groq.com/openai/v1/audio/transcriptions";
const OWN: &str = "https://whisper.bezrabotnyi.com/v1/audio/transcriptions";
const MAX_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct Transcription {
    text: String,
}

#[derive(Serialize)]
struct Measurement {
    model: &'static str,
    text: String,
    elapsed_ms: u128,
    word_errors: usize,
    word_error_rate: f64,
}

fn words(text: &str) -> Vec<String> {
    let normalized: String = text
        .chars()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'ё' => 'е',
            _ if c.is_alphanumeric() => c,
            _ => ' ',
        })
        .collect();
    normalized.split_whitespace().map(str::to_owned).collect()
}

fn word_errors(reference: &[String], hypothesis: &[String]) -> usize {
    let mut row: Vec<_> = (0..=hypothesis.len()).collect();
    for (i, expected) in reference.iter().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, actual) in hypothesis.iter().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (diagonal + usize::from(expected != actual))
                .min(above + 1)
                .min(row[j] + 1);
            diagonal = above;
        }
    }
    row[hypothesis.len()]
}

fn admit_clip(size: u64, seconds: f64) -> bool {
    size <= MAX_BYTES && seconds > 0.0 && seconds <= 10.0
}

fn credential(name: &str) -> Result<String, Box<dyn Error>> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| format!("{name} is not set; no audio sent").into())
}

fn send(
    client: &Client,
    url: &str,
    model: &'static str,
    key: &str,
    audio: &[u8],
    reference: &[String],
) -> Result<Measurement, Box<dyn Error>> {
    let form = multipart::Form::new()
        .text("model", model)
        .text("language", "ru")
        .text("response_format", "json")
        .part(
            "file",
            multipart::Part::bytes(audio.to_vec())
                .file_name("clip.wav")
                .mime_str("audio/wav")?,
        );
    let started = Instant::now();
    let response = client
        .post(url)
        .bearer_auth(key)
        .multipart(form)
        .send()
        .map_err(|error| format!("{model}: {}", error.without_url()))?;
    if !response.status().is_success() {
        return Err(format!("{model}: HTTP {}", response.status()).into());
    }
    let body: Transcription = response
        .json()
        .map_err(|_| format!("{model}: invalid transcription JSON"))?;
    let elapsed_ms = started.elapsed().as_millis();
    let word_errors = word_errors(reference, &words(&body.text));
    Ok(Measurement {
        model,
        text: body.text,
        elapsed_ms,
        word_errors,
        word_error_rate: word_errors as f64 / reference.len() as f64,
    })
}

fn check_clip(path: &Path) -> Result<(), Box<dyn Error>> {
    let info = path.metadata()?;
    if !info.is_file() || path.extension().and_then(|ext| ext.to_str()) != Some("wav") {
        return Err("use a regular .wav file".into());
    }
    if info.len() > MAX_BYTES {
        return Err("use a WAV no larger than 2 MiB".into());
    }
    let probe = Command::new("ffprobe")
        .args([
            "-v",
            "error",
            "-f",
            "wav",
            "-show_entries",
            "format=duration",
            "-of",
            "csv=p=0",
            "-i",
        ])
        .arg(path)
        .output()?;
    let seconds = std::str::from_utf8(&probe.stdout)?.trim().parse::<f64>()?;
    if !probe.status.success() || !admit_clip(info.len(), seconds) {
        return Err("use a WAV up to 10 seconds long".into());
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn Error>> {
    let mut args = std::env::args_os().skip(1);
    let Some((flag, path, text)) = args
        .next()
        .zip(args.next())
        .zip(args.next())
        .map(|((flag, path), text)| (flag, path, text))
    else {
        return Err("usage: speech-online-first --public-only CLIP.wav 'reference text'".into());
    };
    if flag != "--public-only" || args.next().is_some() {
        return Err("this benchmark accepts only explicitly designated public audio".into());
    }
    let Some(text) = text.to_str() else {
        return Err("reference text must be UTF-8".into());
    };
    let reference = words(text);
    if reference.is_empty() {
        return Err("reference text must contain at least one word".into());
    }
    let groq_key = credential("GROQ_API_KEY")?;
    let own_key = credential("WHISPER_API_KEY")?;
    let path = Path::new(&path);
    check_clip(path)?;
    let audio = std::fs::read(path)?;
    let client = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never())
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(30))
        .build()?;
    println!(
        "{}",
        serde_json::to_string(&send(
            &client,
            GROQ,
            "whisper-large-v3",
            &groq_key,
            &audio,
            &reference,
        )?)?
    );
    println!(
        "{}",
        serde_json::to_string(&send(
            &client,
            OWN,
            "gigaam-v3",
            &own_key,
            &audio,
            &reference,
        )?)?
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn russian_words_ignore_case_yo_and_punctuation() {
        assert_eq!(words("Ёлка, ещё! 25"), ["елка", "еще", "25"]);
        assert!(words("…?!").is_empty());
    }

    #[test]
    fn counts_edits_against_reference() {
        for (reference, hypothesis, expected) in [
            ("как тебя зовут", "как тебя зовут", 0),
            ("как тебя зовут", "как вас зовут", 1),
            ("как тебя зовут", "как зовут", 1),
            ("как тебя зовут", "а как тебя зовут", 1),
            ("как тебя зовут", "", 3),
        ] {
            assert_eq!(word_errors(&words(reference), &words(hypothesis)), expected);
        }
    }

    #[test]
    fn enforces_public_probe_size_and_duration_bounds() {
        assert!(admit_clip(MAX_BYTES, 10.0));
        assert!(!admit_clip(MAX_BYTES + 1, 10.0));
        assert!(!admit_clip(100, 10.01));
        assert!(!admit_clip(100, 0.0));
        assert!(!admit_clip(100, f64::NAN));
    }
}
