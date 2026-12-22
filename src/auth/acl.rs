use axum::http::StatusCode;
use axum::response::Response;

use crate::api::json_error;
use crate::db::{Database, LibraryRecord, PlaylistRecord, UserRecord};

/// 返回用户可见的媒体库 ID 白名单；`None` 表示管理员（全部可见），`Some(vec)` 表示仅这些库可见。
pub fn visible_library_ids(db: &Database, user: &UserRecord) -> Result<Option<Vec<String>>, String> {
    if user.is_admin {
        return Ok(None);
    }
    let ids = db.get_user_library_permissions(&user.id)?;
    Ok(Some(ids))
}

/// 返回用户可见的完整媒体库列表。
pub fn visible_libraries(db: &Database, user: &UserRecord) -> Result<Vec<LibraryRecord>, String> {
    let all = db.list_libraries()?;
    if user.is_admin {
        return Ok(all);
    }
    let allowed = db.get_user_library_permissions(&user.id)?;
    Ok(all.into_iter().filter(|l| allowed.contains(&l.id)).collect())
}

/// 检查用户是否可访问指定媒体库。
pub fn can_access_library(db: &Database, user: &UserRecord, library_id: &str) -> Result<bool, String> {
    if user.is_admin {
        return Ok(true);
    }
    let allowed = db.get_user_library_permissions(&user.id)?;
    Ok(allowed.iter().any(|id| id == library_id))
}

/// 检查用户是否可访问指定媒体条目。
pub fn can_access_item(db: &Database, user: &UserRecord, item_id: &str) -> Result<bool, String> {
    if user.is_admin {
        return Ok(true);
    }
    let Some(item) = db.get_media_item(item_id)? else {
        return Ok(false);
    };
    can_access_library(db, user, &item.library_id)
}

/// 检查用户是否可访问指定播放列表（拥有者、公开列表或管理员）。
pub fn can_access_playlist(user: &UserRecord, playlist: &PlaylistRecord) -> bool {
    user.is_admin || playlist.is_public || playlist.owner_user_id == user.id
}

/// 检查用户是否可修改指定播放列表（拥有者或管理员）。
pub fn can_modify_playlist(user: &UserRecord, playlist: &PlaylistRecord) -> bool {
    user.is_admin || playlist.owner_user_id == user.id
}

/// 管理员权限校验，非管理员返回 403 Forbidden。
pub fn require_admin(user: &UserRecord) -> Result<(), Response> {
    if user.is_admin {
        Ok(())
    } else {
        Err(json_error(StatusCode::FORBIDDEN, "需要管理员权限"))
    }
}
