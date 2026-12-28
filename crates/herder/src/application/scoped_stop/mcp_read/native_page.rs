use super::*;

#[derive(serde::Serialize, serde::Deserialize)]
pub(in crate::application::scoped_stop) struct FragmentCursor {
    pub(in crate::application::scoped_stop) session: String,
    pub(in crate::application::scoped_stop) native: Option<String>,
    pub(in crate::application::scoped_stop) index: usize,
    pub(in crate::application::scoped_stop) offset: usize,
    pub(in crate::application::scoped_stop) digest: String,
}

pub(in crate::application::scoped_stop) fn observed_native_page(
    session: &SessionRef,
    page: Value,
    source: Option<&str>,
    resume: Option<FragmentCursor>,
    observe: impl FnOnce(&Value),
) -> Result<Value, ()> {
    let result = native_page(session, page.clone(), source, resume)?;
    // The observer receives native messages only after cursor validation.
    observe(&page);
    Ok(result)
}

pub(in crate::application::scoped_stop) fn native_page(
    session: &SessionRef,
    mut page: Value,
    source: Option<&str>,
    resume: Option<FragmentCursor>,
) -> Result<Value, ()> {
    let bytes = serde_json::to_vec(&page["messages"]).map_err(|_| ())?;
    let next = match page["next_cursor"].as_str() {
        Some(cursor) if !cursor.is_empty() && cursor.len() <= 2048 => Some(format!(
            "message-native-v1:{}",
            URL_SAFE_NO_PAD.encode(json!([session.0, cursor]).to_string())
        )),
        Some(_) => return Err(()),
        None if page["next_cursor"].is_null() => None,
        None => return Err(()),
    };
    if bytes.len() > 16 * 1024 * 1024 || resume.is_some() {
        let digest =
            URL_SAFE_NO_PAD.encode(Sha256::digest(serde_json::to_vec(&page).map_err(|_| ())?));
        let (index, offset) = match resume {
            Some(cursor) if cursor.digest == digest => (cursor.index, cursor.offset),
            Some(_) => return Err(()),
            None => (0, 0),
        };
        let messages = page["messages"].as_array().ok_or(())?;
        let mut message = messages.get(index).cloned().ok_or(())?;
        let text = message["text"].as_str().ok_or(())?;
        if offset > text.len() || !text.is_char_boundary(offset) {
            return Err(());
        }
        let mut end = offset.saturating_add(2 * 1024 * 1024).min(text.len());
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        let more_text = end < text.len();
        let fragment = text[offset..end].to_owned();
        let position = if more_text {
            Some((index, end))
        } else if index + 1 < messages.len() {
            Some((index + 1, 0))
        } else {
            None
        };
        let next = match position {
            Some((index, offset)) => Some(format!(
                "message-fragment-v1:{}",
                URL_SAFE_NO_PAD.encode(
                    serde_json::to_vec(&FragmentCursor {
                        session: session.0.clone(),
                        native: source.map(str::to_owned),
                        index,
                        offset,
                        digest,
                    })
                    .map_err(|_| ())?
                )
            )),
            None => next,
        };
        message["text"] = json!(fragment);
        message["fragment"] = json!({"offset":offset,"last":!more_text});
        if serde_json::to_vec(&message).map_err(|_| ())?.len() > 16 * 1024 * 1024 {
            return Err(());
        }
        return Ok(
            json!({"session_ref":session.0,"page":{"messages":[message],"next_cursor":next,"complete":next.is_none(),"consistency":"live"}}),
        );
    }
    page["next_cursor"] = json!(next);
    page["complete"] = json!(next.is_none());
    page["consistency"] = json!("live");
    Ok(json!({"session_ref":session.0,"page":page}))
}
