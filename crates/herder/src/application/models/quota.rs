//! Quota reader trait and the caller-owned quota cache.

use super::types::*;
use crate::domain::address::InstanceRef;
use std::collections::HashMap;

#[allow(async_fn_in_trait)]
pub trait QuotaReader {
    fn instance(&self) -> &InstanceRef;
    async fn read_quota(&self) -> Result<QuotaSnapshot, ModelCatalogError>;
}

/// Caller-owned cache. A failed refresh evicts the old value: an unavailable
/// source must not silently turn a previous observation into current quota.
#[derive(Debug, Default)]
pub struct QuotaCache {
    entries: HashMap<InstanceRef, QuotaSnapshot>,
}

impl QuotaCache {
    pub fn get(
        &self,
        instance: &InstanceRef,
        now_ms: u64,
        max_age_ms: u64,
    ) -> Option<&QuotaSnapshot> {
        self.entries.get(instance).filter(|snapshot| {
            now_ms >= snapshot.checked_at_ms
                && now_ms - snapshot.checked_at_ms <= max_age_ms
                && snapshot
                    .valid_until_ms
                    .is_none_or(|deadline| now_ms < deadline)
        })
    }

    pub async fn refresh<R: QuotaReader>(
        &mut self,
        expected: &InstanceRef,
        reader: &R,
    ) -> Result<&QuotaSnapshot, ModelCatalogError> {
        if reader.instance() != expected {
            self.entries.remove(expected);
            return Err(ModelCatalogError::InstanceMismatch {
                expected: expected.clone(),
                observed: reader.instance().clone(),
            });
        }
        let snapshot = match reader.read_quota().await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                self.entries.remove(expected);
                return Err(error);
            }
        };
        if snapshot.instance != *expected {
            self.entries.remove(expected);
            return Err(ModelCatalogError::InstanceMismatch {
                expected: expected.clone(),
                observed: snapshot.instance,
            });
        }
        Ok(self
            .entries
            .entry(expected.clone())
            .insert_entry(snapshot)
            .into_mut())
    }
}
