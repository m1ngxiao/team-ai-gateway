use rusqlite::{params, OptionalExtension, Result, Row};

use super::Storage;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpenaiFileBinding {
    pub file_id: String,
    pub platform_key_hash: String,
    pub account_id: String,
    pub file_name: Option<String>,
    pub mime_type: Option<String>,
    pub purpose: Option<String>,
    pub byte_size: Option<i64>,
    pub status: String,
    pub created_at: i64,
    pub updated_at: i64,
    pub last_used_at: i64,
}

pub(super) fn delete_openai_file_bindings_for_account_sql() -> &'static str {
    "DELETE FROM openai_file_bindings WHERE account_id = ?1"
}

fn map_openai_file_binding_row(row: &Row<'_>) -> Result<OpenaiFileBinding> {
    Ok(OpenaiFileBinding {
        file_id: row.get(0)?,
        platform_key_hash: row.get(1)?,
        account_id: row.get(2)?,
        file_name: row.get(3)?,
        mime_type: row.get(4)?,
        purpose: row.get(5)?,
        byte_size: row.get(6)?,
        status: row.get(7)?,
        created_at: row.get(8)?,
        updated_at: row.get(9)?,
        last_used_at: row.get(10)?,
    })
}

impl Storage {
    pub fn upsert_openai_file_binding(&self, binding: &OpenaiFileBinding) -> Result<()> {
        self.conn.execute(
            "INSERT INTO openai_file_bindings (
                file_id,
                platform_key_hash,
                account_id,
                file_name,
                mime_type,
                purpose,
                byte_size,
                status,
                created_at,
                updated_at,
                last_used_at
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
            ON CONFLICT(file_id) DO UPDATE SET
                platform_key_hash = excluded.platform_key_hash,
                account_id = excluded.account_id,
                file_name = COALESCE(excluded.file_name, openai_file_bindings.file_name),
                mime_type = COALESCE(excluded.mime_type, openai_file_bindings.mime_type),
                purpose = COALESCE(excluded.purpose, openai_file_bindings.purpose),
                byte_size = COALESCE(excluded.byte_size, openai_file_bindings.byte_size),
                status = excluded.status,
                updated_at = excluded.updated_at,
                last_used_at = excluded.last_used_at",
            params![
                binding.file_id,
                binding.platform_key_hash,
                binding.account_id,
                binding.file_name,
                binding.mime_type,
                binding.purpose,
                binding.byte_size,
                binding.status,
                binding.created_at,
                binding.updated_at,
                binding.last_used_at,
            ],
        )?;
        Ok(())
    }

    pub fn get_openai_file_binding(&self, file_id: &str) -> Result<Option<OpenaiFileBinding>> {
        self.conn
            .query_row(
                "SELECT file_id, platform_key_hash, account_id, file_name, mime_type, purpose,
                        byte_size, status, created_at, updated_at, last_used_at
                 FROM openai_file_bindings
                 WHERE file_id = ?1",
                [file_id],
                map_openai_file_binding_row,
            )
            .optional()
    }

    pub fn get_openai_file_binding_for_key(
        &self,
        platform_key_hash: &str,
        file_id: &str,
    ) -> Result<Option<OpenaiFileBinding>> {
        self.conn
            .query_row(
                "SELECT file_id, platform_key_hash, account_id, file_name, mime_type, purpose,
                        byte_size, status, created_at, updated_at, last_used_at
                 FROM openai_file_bindings
                 WHERE file_id = ?1 AND platform_key_hash = ?2",
                params![file_id, platform_key_hash],
                map_openai_file_binding_row,
            )
            .optional()
    }

    pub fn touch_openai_file_bindings(&self, file_ids: &[String], now: i64) -> Result<()> {
        for file_id in file_ids {
            let trimmed = file_id.trim();
            if trimmed.is_empty() {
                continue;
            }
            self.conn.execute(
                "UPDATE openai_file_bindings SET last_used_at = ?1 WHERE file_id = ?2",
                params![now, trimmed],
            )?;
        }
        Ok(())
    }

    pub fn delete_openai_file_binding_for_key(
        &self,
        platform_key_hash: &str,
        file_id: &str,
    ) -> Result<bool> {
        let affected = self.conn.execute(
            "DELETE FROM openai_file_bindings WHERE file_id = ?1 AND platform_key_hash = ?2",
            params![file_id, platform_key_hash],
        )?;
        Ok(affected > 0)
    }

    pub fn delete_stale_openai_file_bindings(&self, older_than_ts: i64) -> Result<usize> {
        self.conn.execute(
            "DELETE FROM openai_file_bindings WHERE last_used_at < ?1",
            [older_than_ts],
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::Account;

    #[test]
    fn openai_file_binding_crud_and_account_cleanup() {
        let mut storage = Storage::open_in_memory().expect("open in-memory storage");
        storage.init().expect("init schema");

        let now = 1_797_000_000;
        storage
            .insert_account(&Account {
                id: "acc-files-1".to_string(),
                label: "files-1".to_string(),
                issuer: "https://auth.openai.com".to_string(),
                chatgpt_account_id: Some("cgpt-1".to_string()),
                workspace_id: None,
                group_name: None,
                sort: 0,
                status: "active".to_string(),
                created_at: now,
                updated_at: now,
            })
            .expect("insert account");

        let record = OpenaiFileBinding {
            file_id: "file_abc123".to_string(),
            platform_key_hash: "key_hash_a".to_string(),
            account_id: "acc-files-1".to_string(),
            file_name: Some("clip.mp3".to_string()),
            mime_type: Some("audio/mpeg".to_string()),
            purpose: Some("user_data".to_string()),
            byte_size: Some(4096),
            status: "processed".to_string(),
            created_at: now,
            updated_at: now,
            last_used_at: now,
        };
        storage
            .upsert_openai_file_binding(&record)
            .expect("upsert binding");

        assert_eq!(
            storage
                .get_openai_file_binding_for_key("key_hash_a", "file_abc123")
                .expect("read own key"),
            Some(record.clone())
        );
        assert_eq!(
            storage
                .get_openai_file_binding_for_key("key_hash_b", "file_abc123")
                .expect("other key cannot read"),
            None
        );

        storage
            .touch_openai_file_bindings(&["file_abc123".to_string()], now + 500)
            .expect("touch binding");
        let touched = storage
            .get_openai_file_binding("file_abc123")
            .expect("get touched")
            .expect("exists");
        assert_eq!(touched.last_used_at, now + 500);

        storage
            .delete_account("acc-files-1")
            .expect("delete account cleans up file bindings");
        assert_eq!(
            storage
                .get_openai_file_binding("file_abc123")
                .expect("after delete account"),
            None
        );
    }
}
