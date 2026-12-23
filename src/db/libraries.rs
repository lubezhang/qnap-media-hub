use rusqlite::{params, OptionalExtension};
use uuid::Uuid;

use crate::db::{now_iso, row_to_library, Database, LibraryAgentPrefs, LibraryRecord};

impl Database {
    pub fn create_library(
        &self,
        name: &str,
        collection_type: &str,
        paths: &[String],
        prefer_nfo: bool,
    ) -> Result<LibraryRecord, String> {
        self.create_library_ext(name, collection_type, paths, prefer_nfo, false, None, true, false)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_library_ext(
        &self,
        name: &str,
        collection_type: &str,
        paths: &[String],
        prefer_nfo: bool,
        enable_watch: bool,
        language: Option<&str>,
        auto_collections: bool,
        hidden_from_home: bool,
    ) -> Result<LibraryRecord, String> {
        let default_agent = if collection_type.eq_ignore_ascii_case("other")
            || collection_type.eq_ignore_ascii_case("homevideos")
        {
            "tv.plex.agents.none"
        } else {
            "auto"
        };
        self.create_library_full(
            name,
            collection_type,
            paths,
            prefer_nfo,
            enable_watch,
            language,
            auto_collections,
            hidden_from_home,
            default_agent,
            &LibraryAgentPrefs::default(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_library_full(
        &self,
        name: &str,
        collection_type: &str,
        paths: &[String],
        prefer_nfo: bool,
        enable_watch: bool,
        language: Option<&str>,
        auto_collections: bool,
        hidden_from_home: bool,
        agent: &str,
        agent_prefs: &LibraryAgentPrefs,
    ) -> Result<LibraryRecord, String> {
        let ctype = if collection_type.eq_ignore_ascii_case("tvshows")
            || collection_type.eq_ignore_ascii_case("series")
            || collection_type.eq_ignore_ascii_case("show")
        {
            "tvshows".to_string()
        } else if collection_type.eq_ignore_ascii_case("other")
            || collection_type.eq_ignore_ascii_case("homevideos")
        {
            "other".to_string()
        } else {
            "movies".to_string()
        };
        let id = Uuid::new_v4().simple().to_string();
        let created_at = now_iso();
        let paths_json = serde_json::to_string(paths).map_err(|e| e.to_string())?;
        let lang = language.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let clean_agent = {
            let trimmed = agent.trim();
            if trimmed.is_empty() {
                if ctype == "other" {
                    "tv.plex.agents.none".to_string()
                } else {
                    "auto".to_string()
                }
            } else {
                trimmed.to_string()
            }
        };
        let agent_prefs_json =
            serde_json::to_string(agent_prefs).unwrap_or_else(|_| "{}".to_string());
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute(
            "INSERT INTO libraries (id, name, collection_type, paths_json, prefer_nfo, enable_watch, language, auto_collections, hidden_from_home, agent, agent_prefs_json, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![
                id,
                name,
                ctype,
                paths_json,
                prefer_nfo as i32,
                enable_watch as i32,
                lang,
                auto_collections as i32,
                hidden_from_home as i32,
                clean_agent,
                agent_prefs_json,
                created_at
            ],
        )
        .map_err(|e| e.to_string())?;
        Ok(LibraryRecord {
            id,
            name: name.to_string(),
            collection_type: ctype,
            paths: paths.to_vec(),
            prefer_nfo,
            enable_watch,
            language: lang,
            auto_collections,
            hidden_from_home,
            agent: clean_agent,
            agent_prefs: agent_prefs.clone(),
            created_at,
        })
    }

    pub fn list_libraries(&self) -> Result<Vec<LibraryRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        let mut stmt = conn
            .prepare(
                "SELECT id, name, collection_type, paths_json, prefer_nfo, enable_watch,
                        language, COALESCE(auto_collections, 1), COALESCE(hidden_from_home, 0),
                        COALESCE(agent, 'auto'), COALESCE(agent_prefs_json, '{}'), created_at
                 FROM libraries ORDER BY created_at",
            )
            .map_err(|e| e.to_string())?;
        let rows = stmt
            .query_map([], row_to_library)
            .map_err(|e| e.to_string())?;
        rows.collect::<Result<Vec<_>, _>>().map_err(|e| e.to_string())
    }

    pub fn get_library(&self, id: &str) -> Result<Option<LibraryRecord>, String> {
        let conn = self.read_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.query_row(
            "SELECT id, name, collection_type, paths_json, prefer_nfo, enable_watch,
                    language, COALESCE(auto_collections, 1), COALESCE(hidden_from_home, 0),
                    COALESCE(agent, 'auto'), COALESCE(agent_prefs_json, '{}'), created_at
             FROM libraries WHERE id = ?1",
            params![id],
            row_to_library,
        )
        .optional()
        .map_err(|e| e.to_string())
    }

    pub fn update_library(
        &self,
        id: &str,
        name: &str,
        paths: &[String],
        prefer_nfo: bool,
        enable_watch: bool,
    ) -> Result<Option<LibraryRecord>, String> {
        let existing = self.get_library(id)?;
        let Some(lib) = existing else {
            return Ok(None);
        };
        self.update_library_ext(
            id,
            name,
            paths,
            prefer_nfo,
            enable_watch,
            lib.language.as_deref(),
            lib.auto_collections,
            lib.hidden_from_home,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_library_ext(
        &self,
        id: &str,
        name: &str,
        paths: &[String],
        prefer_nfo: bool,
        enable_watch: bool,
        language: Option<&str>,
        auto_collections: bool,
        hidden_from_home: bool,
    ) -> Result<Option<LibraryRecord>, String> {
        let existing = self.get_library(id)?;
        let Some(lib) = existing else {
            return Ok(None);
        };
        self.update_library_full(
            id,
            name,
            paths,
            prefer_nfo,
            enable_watch,
            language,
            auto_collections,
            hidden_from_home,
            &lib.agent,
            &lib.agent_prefs,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_library_full(
        &self,
        id: &str,
        name: &str,
        paths: &[String],
        prefer_nfo: bool,
        enable_watch: bool,
        language: Option<&str>,
        auto_collections: bool,
        hidden_from_home: bool,
        agent: &str,
        agent_prefs: &LibraryAgentPrefs,
    ) -> Result<Option<LibraryRecord>, String> {
        let paths_json = serde_json::to_string(paths).map_err(|e| e.to_string())?;
        let lang = language.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
        let clean_agent = {
            let t = agent.trim();
            if t.is_empty() { "auto".to_string() } else { t.to_string() }
        };
        let agent_prefs_json =
            serde_json::to_string(agent_prefs).unwrap_or_else(|_| "{}".to_string());
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        let changed = conn
            .execute(
                "UPDATE libraries SET name = ?1, paths_json = ?2, prefer_nfo = ?3, enable_watch = ?4,
                        language = ?5, auto_collections = ?6, hidden_from_home = ?7,
                        agent = ?8, agent_prefs_json = ?9
                 WHERE id = ?10",
                params![
                    name,
                    paths_json,
                    prefer_nfo as i32,
                    enable_watch as i32,
                    lang,
                    auto_collections as i32,
                    hidden_from_home as i32,
                    clean_agent,
                    agent_prefs_json,
                    id
                ],
            )
            .map_err(|e| e.to_string())?;
        drop(conn);
        if changed == 0 {
            return Ok(None);
        }
        self.get_library(id)
    }

    pub fn delete_library(&self, id: &str) -> Result<(), String> {
        let conn = self.write_lock().map_err(|_| "数据库锁异常".to_string())?;
        conn.execute("DELETE FROM libraries WHERE id = ?1", params![id])
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}
