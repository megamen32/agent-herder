use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use herder::domain::attachment::MAX_ATTACHMENT_BYTES;
use std::time::Instant;

/// The owner deleted the topic. Telegram has no code of its own for it.
pub(super) const NO_TOPIC: i64 = -1;

pub(super) struct Bot {
    pub conflict: Mutex<Option<Instant>>,
    pub base: String,
    pub token: String,
    pub client: reqwest::Client,
    pub channels: PathBuf,
}
pub(super) fn has_transcription_media(m: &Value) -> bool {
    transcription_media(m).is_some()
}

fn transcription_media(m: &Value) -> Option<(&Value, &'static str)> {
    if m["voice"].is_object() {
        return Some((&m["voice"], "audio/ogg"));
    }
    if m["audio"].is_object() {
        return Some((&m["audio"], "audio/mpeg"));
    }
    if m["video_note"].is_object() {
        return Some((&m["video_note"], "video/mp4"));
    }
    None
}

impl Bot {
    pub async fn call(&self, method: &str, args: Value) -> Result<Value, i64> {
        let mut wait = 1;
        loop {
            let reply = async {
                let response = self
                    .client
                    .post(format!("{}/bot{}/{method}", self.base, self.token))
                    .json(&args)
                    .send()
                    .await?;
                response.json::<Value>().await
            }
            .await
            .map_err(reqwest::Error::without_url);
            if let Ok(v) = reply {
                if v["ok"] == true {
                    return Ok(v["result"].clone());
                }
                match v["error_code"].as_i64().unwrap_or(500) {
                    429 => {
                        sleep(Duration::from_secs(
                            v["parameters"]["retry_after"].as_u64().unwrap_or(1),
                        ))
                        .await;
                        continue;
                    }
                    409 => {
                        let mut conflict = self.conflict.lock().unwrap();
                        if conflict.is_none_or(|t: Instant| t.elapsed().as_secs() >= 60) {
                            herder::qlog!("telegram mirror: another poller");
                            *conflict = Some(Instant::now());
                        }
                    }
                    403 => {
                        return Err(403);
                    }
                    400 if v["description"]
                        .as_str()
                        .is_some_and(|d| d.contains("thread not found")) =>
                    {
                        return Err(NO_TOPIC);
                    }
                    code if code < 500 => return Err(code),
                    _ => {}
                }
            }
            sleep(Duration::from_secs(wait)).await;
            wait = (wait * 2).min(60);
        }
    }
    pub async fn send(&self, p: Place, text: &str) -> Result<Vec<i64>, i64> {
        self.reply(p, text, None).await
    }
    pub async fn reply(&self, p: Place, text: &str, target: Option<i64>) -> Result<Vec<i64>, i64> {
        let mut ids = vec![];
        for (plain, html) in chunks(text) {
            let mut args = json!({"chat_id":p.chat,"message_thread_id":p.topic,"text":html,"parse_mode":"HTML"});
            if let Some(id) = target {
                args["reply_parameters"] =
                    json!({"message_id":id,"allow_sending_without_reply":true});
            }
            let reply = match self.call("sendMessage", args.clone()).await {
                Err(400) => {
                    args.as_object_mut().unwrap().remove("parse_mode");
                    args["text"] = json!(plain);
                    self.call("sendMessage", args).await?
                }
                other => other?,
            };
            ids.push(reply["message_id"].as_i64().ok_or(500)?);
        }
        Ok(ids)
    }
    pub async fn react(&self, p: Place, id: i64, emoji: &str) {
        let reaction =
            json!({"chat_id":p.chat,"message_id":id,"reaction":[{"type":"emoji","emoji":emoji}]});
        let _ = self.call("setMessageReaction", reaction).await;
    }
    pub async fn files(&self, m: &Value) -> Result<Vec<Value>, &'static str> {
        const BIG: &str = "Не отправлено: вложения превышают 2 МиБ.";
        const FAILED: &str = "Не отправлено: не удалось получить файл.";
        if transcription_media(m).is_some() {
            return Ok(vec![]);
        }
        let photo = m["photo"].as_array().and_then(|a| a.last());
        let file = photo.unwrap_or(&m["document"]);
        if file.is_null() {
            return if m["text"].is_string() {
                Ok(vec![])
            } else {
                Err("Этот тип сообщения пока нельзя передать.")
            };
        }
        if file["file_size"].as_u64().unwrap_or(0) > MAX_ATTACHMENT_BYTES as u64 {
            return Err(BIG);
        }
        let info = self
            .call("getFile", json!({"file_id":file["file_id"]}))
            .await
            .map_err(|_| FAILED)?;
        if info["file_size"].as_u64().unwrap_or(0) > MAX_ATTACHMENT_BYTES as u64 {
            return Err(BIG);
        }
        let path = info["file_path"].as_str().ok_or(FAILED)?;
        let mut res = self
            .client
            .get(format!("{}/file/bot{}/{path}", self.base, self.token))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            .map_err(|_| FAILED)?;
        let mut data = vec![];
        while let Some(chunk) = res.chunk().await.map_err(|_| FAILED)? {
            if data.len() + chunk.len() > MAX_ATTACHMENT_BYTES {
                return Err(BIG);
            }
            data.extend_from_slice(&chunk);
        }
        let (name, mime) = if photo.is_some() {
            ("photo.jpg", "image/jpeg")
        } else {
            (
                file["file_name"].as_str().unwrap_or("file.bin"),
                file["mime_type"]
                    .as_str()
                    .unwrap_or("application/octet-stream"),
            )
        };
        Ok(vec![
            json!({"name":name,"mime_type":mime,"data_base64":STANDARD.encode(data)}),
        ])
    }

    /// Downloads and transcribes Telegram voice, audio, or video-note media.
    pub async fn media_text(&self, m: &Value) -> Result<Option<String>, String> {
        let Some((file, mime)) = transcription_media(m) else {
            return Ok(None);
        };
        const LIMIT: usize = 20 * 1024 * 1024;
        if file["file_size"]
            .as_u64()
            .is_some_and(|size| size > LIMIT as u64)
        {
            return Err(
                "Голосовое сообщение слишком длинное: Telegram позволяет скачать не более 20 МиБ."
                    .into(),
            );
        }
        let info = self
            .call("getFile", json!({"file_id":file["file_id"]}))
            .await
            .map_err(|_| {
                "Не удалось получить запись из Telegram: попробуйте отправить её ещё раз."
                    .to_owned()
            })?;
        if info["file_size"]
            .as_u64()
            .is_some_and(|size| size > LIMIT as u64)
        {
            return Err(
                "Голосовое сообщение слишком длинное: Telegram позволяет скачать не более 20 МиБ."
                    .into(),
            );
        }
        let path = info["file_path"].as_str().ok_or_else(|| {
            "Не удалось получить запись из Telegram: попробуйте отправить её ещё раз.".to_owned()
        })?;
        let mut response = self
            .client
            .get(format!("{}/file/bot{}/{path}", self.base, self.token))
            .send()
            .await
            .and_then(|response| response.error_for_status())
            .map_err(|_| {
                "Не удалось скачать запись из Telegram: попробуйте отправить её ещё раз.".to_owned()
            })?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|_| {
            "Не удалось скачать запись из Telegram: попробуйте отправить её ещё раз.".to_owned()
        })? {
            if bytes.len() + chunk.len() > LIMIT {
                return Err("Голосовое сообщение слишком длинное: Telegram позволяет скачать не более 20 МиБ.".into());
            }
            bytes.extend_from_slice(&chunk);
        }
        let audio = crate::transcription::Audio { bytes, mime };
        crate::transcription::transcribe_in(&self.channels, audio)
            .await
            .map(Some)
            .map_err(|failure| failure.message.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn voice_audio_and_video_note_are_transcription_media() {
        for field in ["voice", "audio", "video_note"] {
            let mut message = json!({});
            message[field] = json!({"file_id":"x"});
            assert!(has_transcription_media(&message));
        }
        assert!(!has_transcription_media(
            &json!({"document":{"file_id":"x"}})
        ));
    }
}
