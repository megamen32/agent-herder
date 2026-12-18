use super::*;
#[derive(Default)]
pub(super) struct Frames {
    pub(super) fragments: HashMap<(String, u64), Assembly>,
}
pub(super) struct Assembly {
    pub(super) count: usize,
    pub(super) bytes: usize,
    pub(super) crc: u32,
    pub(super) received: usize,
    pub(super) parts: HashMap<usize, Vec<u8>>,
}

pub(super) fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = u32::MAX;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

impl Frames {
    pub(super) fn fragment(&mut self, key: (String, u64), wire: &Value) -> Result<Option<Value>, Error> {
        let count =
            usize::try_from(number(&wire["fragmentCount"])?).map_err(|_| Error::ProtocolError)?;
        let index =
            usize::try_from(number(&wire["fragmentIndex"])?).map_err(|_| Error::ProtocolError)?;
        let bytes =
            usize::try_from(number(&wire["logicalBytes"])?).map_err(|_| Error::ProtocolError)?;
        let checksum = string(&wire["checksum"]["value"])?;
        let data = string(&wire["dataBase64"])?;
        if !(1..=1024).contains(&count)
            || index >= count
            || !(1..=MAX_BYTES).contains(&bytes)
            || data.len() > 4 * bytes.div_ceil(3)
            || wire["checksum"]["algorithm"] != "crc32"
            || checksum.len() != 8
            || !checksum
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(Error::ProtocolError);
        }
        let crc = u32::from_str_radix(checksum, 16).map_err(|_| Error::ProtocolError)?;
        if self.fragments.len() >= 4 && !self.fragments.contains_key(&key) {
            return Err(Error::ProtocolError);
        }
        let a = self
            .fragments
            .entry(key.clone())
            .or_insert_with(|| Assembly {
                count,
                bytes,
                crc,
                received: 0,
                parts: HashMap::new(),
            });
        if (a.count, a.bytes, a.crc) != (count, bytes, crc) {
            return Err(Error::ProtocolError);
        }
        let part = STANDARD.decode(data).map_err(|_| Error::ProtocolError)?;
        if let Some(prev) = a.parts.get(&index) {
            if *prev != part {
                return Err(Error::ProtocolError);
            }
            return Ok(None);
        }
        a.received += part.len();
        if a.received > bytes {
            return Err(Error::ProtocolError);
        }
        a.parts.insert(index, part);
        if a.parts.len() != count {
            return Ok(None);
        }
        if a.received != bytes {
            return Err(Error::ProtocolError);
        }
        let mut joined = Vec::with_capacity(bytes);
        for i in 0..count {
            joined.extend_from_slice(&a.parts[&i]);
        }
        self.fragments.remove(&key);
        if crc32(&joined) != crc {
            return Err(Error::ProtocolError);
        }
        serde_json::from_slice(&joined)
            .map(Some)
            .map_err(|_| Error::ProtocolError)
    }

    pub(super) fn accept(&mut self, wire: Value, sub: &str, id: &str) -> Result<Option<Snapshot>, Error> {
        let topic = format!("conversation/{id}");
        if wire["subscriptionId"] != sub || wire["topic"] != topic {
            return Ok(None);
        }
        let frame = match wire["kind"].as_str() {
            Some(kind @ ("complete" | "fragment")) => {
                let ordinal = number(&wire["logicalFrameOrdinal"])?;
                let key = string(&wire["logicalFrameId"])?;
                if ordinal == 0 || wire["wireVersion"] != 3 {
                    return Err(Error::ProtocolError);
                }
                if kind == "fragment" {
                    let Some(f) = self.fragment((key.into(), ordinal), &wire)? else {
                        return Ok(None);
                    };
                    f
                } else {
                    wire["frame"].clone()
                }
            }
            _ => wire,
        };
        if frame["topic"] != topic || frame["subscriptionId"] != sub {
            return Err(Error::ProtocolError);
        }
        if frame["payload"]["kind"] != "snapshot" {
            return Ok(None);
        }
        let snap: Snapshot = serde_json::from_value(frame["payload"]["snapshot"].clone())
            .map_err(|_| Error::ProtocolError)?;
        if snap.session_id != id
            || snap.revision > MAX_SAFE
            || snap.log_epoch.is_empty()
            || frame["fromSeq"] != 0
            || number(&frame["toSeq"])? != snap.seq
            || snap.queue.items.iter().any(|i| i.queue_item_id.is_empty())
        {
            return Err(Error::ProtocolError);
        }
        Ok(Some(snap))
    }
}
