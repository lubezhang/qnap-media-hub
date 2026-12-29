use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use uuid::Uuid;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppConfig {
    pub host: String,
    pub port: u16,
    pub server_name: String,
    pub server_id: String,
    pub log_level: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            host: "0.0.0.0".to_string(),
            port: 8620,
            server_name: "QnapMediaHub".to_string(),
            server_id: Uuid::new_v4().simple().to_string(),
            log_level: "info".to_string(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub data_dir: PathBuf,
    pub db_path: PathBuf,
    pub images_dir: PathBuf,
    pub logs_dir: PathBuf,
    pub tmp_dir: PathBuf,
    pub config_path: PathBuf,
    pub pairing_code_path: PathBuf,
}

impl AppPaths {
    pub fn from_data_dir(data_dir: impl AsRef<Path>) -> Self {
        let data_dir = data_dir.as_ref().to_path_buf();
        Self {
            db_path: data_dir.join("db").join("qnap-media-hub.db"),
            images_dir: data_dir.join("cache").join("images"),
            logs_dir: data_dir.join("logs"),
            tmp_dir: data_dir.join("tmp"),
            config_path: data_dir.join("config.toml"),
            pairing_code_path: data_dir.join("pairing-code.txt"),
            data_dir,
        }
    }

    pub fn ensure_dirs(&self) -> std::io::Result<()> {
        fs::create_dir_all(&self.data_dir)?;
        if let Some(parent) = self.db_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir_all(&self.images_dir)?;
        fs::create_dir_all(&self.logs_dir)?;
        fs::create_dir_all(&self.tmp_dir)?;
        Ok(())
    }

    pub fn load_or_create_config(&self) -> Result<AppConfig, String> {
        self.ensure_dirs().map_err(|e| format!("创建数据目录失败: {e}"))?;
        if self.config_path.exists() {
            let text = fs::read_to_string(&self.config_path)
                .map_err(|e| format!("读取配置文件失败: {e}"))?;
            let cfg: AppConfig =
                toml::from_str(&text).map_err(|e| format!("解析配置文件失败: {e}"))?;
            return Ok(cfg);
        }
        let cfg = AppConfig::default();
        let text = toml::to_string_pretty(&cfg).map_err(|e| format!("序列化配置失败: {e}"))?;
        fs::write(&self.config_path, text).map_err(|e| format!("写入配置文件失败: {e}"))?;
        Ok(cfg)
    }
}
