//! The embedding provider must identify the exact model and every input row.
use super::{DIMENSIONS, MODEL};
use serde::Deserialize;

#[derive(Deserialize)]
pub(super) struct Reply {
    model: String,
    data: Vec<Row>,
}
#[derive(Deserialize)]
struct Row {
    index: usize,
    embedding: Vec<f32>,
}
impl Reply {
    pub(super) fn verified(self, count: usize) -> Result<Vec<Vec<f32>>, String> {
        if self.model != MODEL || self.data.len() != count {
            return Err("embedding model or count mismatch".into());
        }
        let mut ordered = vec![None; count];
        for row in self.data {
            let slot = ordered
                .get_mut(row.index)
                .ok_or("invalid embedding index")?;
            if slot.is_some()
                || row.embedding.len() != DIMENSIONS
                || row.embedding.iter().any(|v| !v.is_finite())
            {
                return Err("invalid embedding row".into());
            }
            *slot = Some(row.embedding);
        }
        ordered
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| "missing embedding row".into())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    fn row(index: usize, value: f32) -> serde_json::Value {
        json!({"index":index,"embedding":vec![value;DIMENSIONS]})
    }
    #[test]
    fn exact_model_indices_and_dimension_are_required() {
        for invalid in [
            json!({"data":[row(0,0.2)]}),
            json!({"model":"other-model","data":[row(0,0.2)]}),
            json!({"model":MODEL,"data":[{"embedding":vec![0.2;DIMENSIONS]}]}),
            json!({"model":MODEL,"data":[row(1,0.2)]}),
            json!({"model":MODEL,"data":[{"index":0,"embedding":[0.2]}]}),
        ] {
            assert!(
                serde_json::from_value::<Reply>(invalid)
                    .ok()
                    .and_then(|r| r.verified(1).ok())
                    .is_none()
            );
        }
        let duplicate: Reply =
            serde_json::from_value(json!({"model":MODEL,"data":[row(0,0.2),row(0,0.3)]})).unwrap();
        assert!(duplicate.verified(2).is_err());
        let reversed: Reply =
            serde_json::from_value(json!({"model":MODEL,"data":[row(1,0.3),row(0,0.2)]})).unwrap();
        assert_eq!(
            reversed.verified(2).unwrap(),
            [vec![0.2; DIMENSIONS], vec![0.3; DIMENSIONS]]
        );
    }
}
