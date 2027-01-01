//! Durable setting writes and reads with compare-and-set and one-shot admission.

use super::super::Writer;
use super::types::*;
#[cfg(target_os = "linux")]
use super::super::change_signal::{Topic, pulse};
use rusqlite::{OptionalExtension, Result, TransactionBehavior, params};

impl Writer {
    pub fn put_setting_once(
        &mut self,
        scope: &str,
        key: &str,
        value: &str,
        now: &str,
    ) -> Result<SettingAdmission> {
        if [scope, key, value, now]
            .iter()
            .any(|part| part.is_empty() || part.len() > 65536)
        {
            return Ok(SettingAdmission::Conflict);
        }
        let tx = self
            .connection
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let stored: Option<String> = tx
            .query_row(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
                params![scope, key],
                |row| row.get(0),
            )
            .optional()?;
        let result = match stored {
            Some(ref existing) if existing == value => SettingAdmission::Existing,
            Some(_) => SettingAdmission::Conflict,
            None => {
                tx.execute(
                    "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,?2,?3,1,?4)",
                    params![scope, key, value, now],
                )?;
                SettingAdmission::Stored
            }
        };
        tx.commit()?;
        #[cfg(target_os = "linux")]
        if matches!(result, SettingAdmission::Stored) && let Some(topic) = Topic::for_setting(scope) {
            pulse::committed(&self.connection, topic);
        }
        Ok(result)
    }

    /// Versioned state in the existing fenced settings store. This does not
    /// create a second automation authority or alter the database schema.
    pub fn get_setting_versioned(&self, scope: &str, key: &str) -> Result<Option<(u64, String)>> {
        self.connection
            .query_row(
                "SELECT revision,value_json FROM settings WHERE scope=?1 AND setting_key=?2",
                params![scope, key],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
    }

    /// Compare-and-set is required for cancellation versus wake dispatch.
    pub fn compare_and_set_setting(
        &mut self,
        scope: &str,
        key: &str,
        expected_revision: u64,
        value: &str,
        now: &str,
    ) -> Result<bool> {
        if expected_revision == 0
            || [scope, key, value, now]
                .iter()
                .any(|v| v.is_empty() || v.len() > 65536)
        {
            return Ok(false);
        }
        let updated = self.connection.execute(
            "UPDATE settings SET value_json=?3,revision=revision+1,updated_at=?4 WHERE scope=?1 AND setting_key=?2 AND revision=?5",
            params![scope,key,value,now,expected_revision]
        )? == 1;
        #[cfg(target_os = "linux")]
        if updated && let Some(topic) = Topic::for_setting(scope) {
            pulse::committed(&self.connection, topic);
        }
        Ok(updated)
    }

    /// A periodic note that the next look can make again. It does not wait for
    /// the disk: a crash of the process loses nothing, a power cut may lose the
    /// last notes. Every other write still waits, and takes earlier notes along.
    pub fn put_progress(&self, scope: &str, key: &str, value: &str, now: &str) -> Result<()> {
        // Inside a transaction its commit decides, and SQLite refuses the change.
        let alone = self.connection.is_autocommit();
        if alone {
            self.connection.pragma_update(None, "synchronous", "NORMAL")?;
        }
        let saved = self.connection.execute(
            "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at)
             VALUES(?1,?2,?3,1,?4) ON CONFLICT(scope,setting_key) DO UPDATE SET
             value_json=excluded.value_json,revision=revision+1,updated_at=excluded.updated_at",
            params![scope, key, value, now],
        );
        if alone {
            self.connection.pragma_update(None, "synchronous", "FULL")?;
        }
        saved.map(|_| ())
    }

    pub fn get_setting(&self, scope: &str, key: &str) -> Result<Option<String>> {
        self.connection
            .query_row(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
                params![scope, key],
                |row| row.get(0),
            )
            .optional()
    }

    pub fn list_settings(&self, scope: &str, key_prefix: &str) -> Result<Vec<(String, String)>> {
        let mut statement = self.connection.prepare(
            "SELECT setting_key,value_json FROM settings WHERE scope=?1 AND substr(setting_key,1,length(?2))=?2 ORDER BY setting_key",
        )?;
        let rows = statement.query_map(params![scope, key_prefix], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
        rows.collect()
    }
}
