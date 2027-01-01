use rusqlite::{params, OptionalExtension, Row};
use uuid::Uuid;

use crate::auth;
use crate::db::{now_iso, row_to_user, stable_id, Database, TokenRecord, UserRecord};

#[derive(Debug)]
pub enum InitialAdminCreateResult {
    Created(UserRecord),
    AlreadyInitialized,
}

impl Database {
    pub fn has_admin_user(&self) -> Result<bool, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM users WHERE is_admin != 0", [], |r| {
                r.get(0)
            })
            .map_err(|e| e.to_string())?;
        Ok(count > 0)
    }

    /// 首次配对原子创建初始管理员：在单个写事务内校验当前尚无管理员，避免并发抢注。
    pub fn create_initial_admin(
        &self,
        username: &str,
        password: &str,
    ) -> Result<InitialAdminCreateResult, String> {
        let id = stable_id(&format!("user:{username}"));
        let password_hash = auth::hash_password(password)?;
        let created_at = now_iso();
        let mut conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("开启初始化管理员事务失败: {e}"))?;
        let admin_cnt: i64 = tx
            .query_row("SELECT COUNT(*) FROM users WHERE is_admin != 0", [], |r| {
                r.get(0)
            })
            .map_err(|e| e.to_string())?;
        if admin_cnt > 0 {
            return Ok(InitialAdminCreateResult::AlreadyInitialized);
        }
        let dup_cnt: i64 = tx
            .query_row(
                "SELECT COUNT(*) FROM users WHERE username = ?1",
                params![username],
                |r| r.get(0),
            )
            .map_err(|e| e.to_string())?;
        if dup_cnt > 0 {
            return Err("该用户名已存在，请更换管理员账号名".to_string());
        }
        tx.execute(
            "INSERT INTO users (id, username, password_hash, is_admin, created_at)
             VALUES (?1, ?2, ?3, 1, ?4)",
            params![id, username, password_hash, created_at],
        )
        .map_err(|e| format!("创建初始管理员失败: {e}"))?;
        tx.commit()
            .map_err(|e| format!("提交初始化管理员事务失败: {e}"))?;
        Ok(InitialAdminCreateResult::Created(UserRecord {
            id,
            username: username.to_string(),
            password_hash,
            is_admin: true,
            created_at,
        }))
    }

    pub fn create_user(
        &self,
        username: &str,
        password: &str,
        is_admin: bool,
    ) -> Result<UserRecord, String> {
        let id = stable_id(&format!("user:{username}"));
        let password_hash = auth::hash_password(password)?;
        let created_at = now_iso();
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO users (id, username, password_hash, is_admin, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![id, username, password_hash, is_admin as i32, created_at],
        )
        .map_err(|e| format!("创建用户失败: {e}"))?;
        Ok(UserRecord {
            id,
            username: username.to_string(),
            password_hash,
            is_admin,
            created_at,
        })
    }

    pub fn get_user_by_username(&self, username: &str) -> Result<Option<UserRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT id, username, password_hash, is_admin, created_at FROM users WHERE username = ?1",
            params![username],
            row_to_user,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn get_user_by_id(&self, id: &str) -> Result<Option<UserRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT id, username, password_hash, is_admin, created_at FROM users WHERE id = ?1",
            params![id],
            row_to_user,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn list_users(&self) -> Result<Vec<UserRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare("SELECT id, username, password_hash, is_admin, created_at FROM users ORDER BY created_at")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], row_to_user)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn update_user_password(&self, user_id: &str, new_password: &str) -> Result<(), String> {
        let password_hash = auth::hash_password(new_password)?;
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "UPDATE users SET password_hash = ?1 WHERE id = ?2",
            params![password_hash, user_id],
        )
        .map_err(|e| e.to_string())?;
        Ok(())
    }

    /// 在写事务内原子变更用户角色，防止多名管理员并发互相降权导致系统变为 0 管理员。
    /// 返回目标用户变更前是否为管理员。
    pub fn update_user_role(&self, user_id: &str, is_admin: bool) -> Result<bool, String> {
        let mut conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("开启角色更新事务失败: {e}"))?;
        let prev_is_admin: Option<i64> = tx
            .query_row(
                "SELECT is_admin FROM users WHERE id = ?1",
                params![user_id],
                |r| r.get(0),
            )
            .optional()
            .map_err(|e| e.to_string())?;
        let Some(prev_flag) = prev_is_admin else {
            return Err("用户不存在".to_string());
        };
        let was_admin = prev_flag != 0;
        if was_admin && !is_admin {
            let admin_cnt: i64 = tx
                .query_row("SELECT COUNT(*) FROM users WHERE is_admin != 0", [], |r| {
                    r.get(0)
                })
                .map_err(|e| e.to_string())?;
            if admin_cnt <= 1 {
                return Err("不能降权系统最后一位管理员".to_string());
            }
        }
        tx.execute(
            "UPDATE users SET is_admin = ?1 WHERE id = ?2",
            params![is_admin as i32, user_id],
        )
        .map_err(|e| e.to_string())?;
        tx.commit().map_err(|e| e.to_string())?;
        Ok(was_admin)
    }

    pub fn delete_user(&self, user_id: &str) -> Result<(), String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM users WHERE id = ?1", params![user_id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn get_user_library_permissions(&self, user_id: &str) -> Result<Vec<String>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare("SELECT library_id FROM user_library_permissions WHERE user_id = ?1")
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map(params![user_id], |r| r.get::<_, String>(0))
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn set_user_library_permissions(
        &self,
        user_id: &str,
        library_ids: &[String],
    ) -> Result<(), String> {
        let mut conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let tx = conn
            .transaction()
            .map_err(|e| format!("开启权限更新事务失败: {e}"))?;
        tx.execute(
            "DELETE FROM user_library_permissions WHERE user_id = ?1",
            params![user_id],
        )
        .map_err(|e| e.to_string())?;
        for lib_id in library_ids {
            tx.execute(
                "INSERT OR IGNORE INTO user_library_permissions (user_id, library_id) VALUES (?1, ?2)",
                params![user_id, lib_id],
            )
            .map_err(|e| e.to_string())?;
        }
        tx.commit().map_err(|e| e.to_string())?;
        Ok(())
    }

    pub fn create_token(
        &self,
        user_id: &str,
        device_id: Option<&str>,
        device_name: Option<&str>,
        client_name: Option<&str>,
    ) -> Result<String, String> {
        self.create_token_with_protocol(user_id, device_id, device_name, client_name, "jellyfin")
    }

    pub fn hash_token(raw: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        h.update(raw.as_bytes());
        format!("sha256:{}", hex::encode(h.finalize()))
    }

    pub fn revoke_user_tokens_except(
        &self,
        user_id: &str,
        keep_raw_token: Option<&str>,
    ) -> Result<usize, String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let changed = if let Some(raw) = keep_raw_token.filter(|s| !s.is_empty()) {
            let hashed = Self::hash_token(raw);
            conn.execute(
                "DELETE FROM access_tokens
                 WHERE user_id = ?1
                   AND token != ?3
                   AND NOT (token NOT LIKE 'sha256:%' AND token = ?2)",
                params![user_id, raw, hashed],
            )
            .map_err(|e| e.to_string())?
        } else {
            conn.execute(
                "DELETE FROM access_tokens WHERE user_id = ?1",
                params![user_id],
            )
            .map_err(|e| e.to_string())?
        };
        Ok(changed)
    }

    pub fn create_token_with_protocol(
        &self,
        user_id: &str,
        device_id: Option<&str>,
        device_name: Option<&str>,
        client_name: Option<&str>,
        protocol: &str,
    ) -> Result<String, String> {
        let token = auth::generate_token();
        let stored_hash = Self::hash_token(&token);
        let token_id = Uuid::new_v4().simple().to_string()[..16].to_string();
        let now = now_iso();
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO access_tokens (token, token_id, user_id, device_id, device_name, client_name, protocol, last_used_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            params![stored_hash, token_id, user_id, device_id, device_name, client_name, protocol, now],
        )
        .map_err(|e| e.to_string())?;
        Ok(token)
    }

    pub fn list_all_tokens(&self, user_id_filter: Option<&str>) -> Result<Vec<TokenRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let map_row = |r: &Row| -> rusqlite::Result<TokenRecord> {
            let tok: String = r.get(1)?;
            let disp = tok.strip_prefix("sha256:").unwrap_or(&tok);
            let preview = if disp.len() > 8 {
                format!("{}...{}", &disp[..4], &disp[disp.len() - 4..])
            } else {
                "****".to_string()
            };
            Ok(TokenRecord {
                token_id: r.get::<_, Option<String>>(0)?.unwrap_or_default(),
                token_preview: preview,
                user_id: r.get(2)?,
                username: r.get(3)?,
                device_id: r.get(4)?,
                device_name: r.get(5)?,
                client_name: r.get(6)?,
                protocol: r.get(7)?,
                last_used_at: r.get(8)?,
                created_at: r.get(9)?,
            })
        };
        if let Some(uid) = user_id_filter {
            let mut stmt = conn
                .prepare(
                    "SELECT t.token_id, t.token, t.user_id, u.username, t.device_id, t.device_name,
                            t.client_name, COALESCE(t.protocol, 'jellyfin'), t.last_used_at, t.created_at
                     FROM access_tokens t
                     LEFT JOIN users u ON u.id = t.user_id
                     WHERE t.user_id = ?1
                     ORDER BY t.last_used_at DESC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt
                .query_map(params![uid], map_row)
                .map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
        } else {
            let mut stmt = conn
                .prepare(
                    "SELECT t.token_id, t.token, t.user_id, u.username, t.device_id, t.device_name,
                            t.client_name, COALESCE(t.protocol, 'jellyfin'), t.last_used_at, t.created_at
                     FROM access_tokens t
                     LEFT JOIN users u ON u.id = t.user_id
                     ORDER BY t.last_used_at DESC",
                )
                .map_err(|e| e.to_string())?;
            let rows = stmt.query_map([], map_row).map_err(|e| e.to_string())?;
            rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
        }
    }

    pub fn revoke_token_by_id(
        &self,
        token_id: &str,
        owner_filter: Option<&str>,
    ) -> Result<bool, String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let changed = if let Some(uid) = owner_filter {
            conn.execute(
                "DELETE FROM access_tokens WHERE token_id = ?1 AND user_id = ?2",
                params![token_id, uid],
            )
            .map_err(|e| e.to_string())?
        } else {
            conn.execute(
                "DELETE FROM access_tokens WHERE token_id = ?1",
                params![token_id],
            )
            .map_err(|e| e.to_string())?
        };
        Ok(changed > 0)
    }

    pub fn get_user_by_token(&self, token: &str) -> Result<Option<UserRecord>, String> {
        let hashed = Self::hash_token(token);
        // 鉴权热路径走只读连接池，彻底消除全局写锁争用
        let user = {
            let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
            conn.query_row(
                "SELECT u.id, u.username, u.password_hash, u.is_admin, u.created_at
                 FROM access_tokens t
                 JOIN users u ON u.id = t.user_id
                 WHERE t.token = ?1 OR (t.token NOT LIKE 'sha256:%' AND t.token = ?2)",
                params![hashed, token],
                row_to_user,
            )
            .optional()
            .map_err(|e| e.to_string())?
        };
        if user.is_some() {
            const TOUCH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(300);
            let should_touch = {
                if let Ok(mut cache) = self.token_touch_cache.lock() {
                    let now = std::time::Instant::now();
                    if cache.len() > 2048 {
                        cache.retain(|_, ts| now.duration_since(*ts) < TOUCH_INTERVAL);
                    }
                    let due = cache
                        .get(&hashed)
                        .map(|ts| now.duration_since(*ts) >= TOUCH_INTERVAL)
                        .unwrap_or(true);
                    if due {
                        cache.insert(hashed.clone(), now);
                    }
                    due
                } else {
                    false
                }
            };
            // 使用 try_lock 非阻塞更新 last_used_at，绝不阻塞 HTTP 请求
            if should_touch {
                if let Ok(conn) = self.write_conn.try_lock() {
                    let _ = conn.execute(
                        "UPDATE access_tokens SET last_used_at = ?1
                         WHERE token = ?2 OR (token NOT LIKE 'sha256:%' AND token = ?3)",
                        params![now_iso(), hashed, token],
                    );
                }
            }
        }
        Ok(user)
    }
}
