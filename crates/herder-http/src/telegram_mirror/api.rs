use super::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use herder::domain::attachment::MAX_ATTACHMENT_BYTES;
use std::time::Instant;

/// The owner deleted the topic. Telegram has no code of its own for it.
pub(super) const NO_TOPIC: i64 = -1;

pub(super) struct Bot {
    pub conflict: Mutex<Option<Instant>>,
    pub base: String,
    pub token: String,
    pub client: reqwest::Client,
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
                    400 if v["description"].as_str().is_some_and(|d| d.contains("thread not found")) => {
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
        self.reply(p,text,None).await
    }
    pub async fn reply(&self, p: Place, text: &str, target:Option<i64>) -> Result<Vec<i64>, i64> {
        let mut ids = vec![];
        for (plain, html) in chunks(text) {
            let mut args = json!({"chat_id":p.chat,"message_thread_id":p.topic,"text":html,"parse_mode":"HTML"});
            if let Some(id)=target {args["reply_parameters"]=json!({"message_id":id,"allow_sending_without_reply":true});}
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

    /// Transcribe a Telegram voice note using Herder's single global Whisper setting.
    pub async fn voice_text(&self, m: &Value) -> Result<Option<String>, String> {
        let voice = &m["voice"];
        if !voice.is_object() {
            return Ok(None);
        }
        let mut document = m.clone();
        document["document"] = json!({
            "file_id": voice["file_id"],
            "file_size": voice["file_size"],
            "file_name": "voice.ogg",
            "mime_type": "audio/ogg",
        });
        let files = self.files(&document).await.map_err(str::to_owned)?;
        let encoded = files
            .first()
            .and_then(|file| file["data_base64"].as_str())
            .ok_or_else(|| "Не удалось получить голосовое сообщение.".to_owned())?;
        let bytes = STANDARD
            .decode(encoded)
            .map_err(|_| "Не удалось декодировать голосовое сообщение.".to_owned())?;
        let config = crate::panel::attachments::transcription::config_from_env()
            .ok_or_else(|| crate::panel::attachments::transcription::NOT_CONFIGURED.to_owned())?;
        let audio = crate::panel::attachments::transcription::Audio {
            bytes,
            mime: "audio/ogg",
        };
        crate::panel::attachments::transcription::transcribe(&config, audio)
            .await
            .map(Some)
            .map_err(|failure| failure.message.to_owned())
    }
}
