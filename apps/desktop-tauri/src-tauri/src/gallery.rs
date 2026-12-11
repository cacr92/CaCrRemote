//! DeskHub device wall commands.
//!
//! The workspace file lives beside the recent-connection records and is
//! written in the same layout as the C++ client (`deskhub.json`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use cacrremote_core::gallery_workspace::{GroupNameError, Workspace};
use cacrremote_core::recent_connection_ids::is_remote_id;
use cacrremote_core::recent_connections_store;
use serde::Serialize;

use crate::AppState;

pub struct Gallery {
    inner: Mutex<Inner>,
}

struct Inner {
    workspace: Workspace,
    path: PathBuf,
}

impl Gallery {
    /// Loads the wall from `directory/deskhub.json`; a malformed file starts
    /// empty instead of blocking the window.
    pub fn new(directory: &Path) -> Self {
        let path = directory.join("deskhub.json");
        let mut workspace = Workspace::new();
        if !workspace.load(&path) {
            workspace = Workspace::new();
        }
        Self {
            inner: Mutex::new(Inner { workspace, path }),
        }
    }

    /// The wall's shared preview settings.
    pub fn stream_settings(&self) -> Result<cacrremote_core::gallery::StreamSettings, String> {
        self.workspace().map(|workspace| workspace.stream_settings)
    }

    fn workspace(&self) -> Result<Workspace, String> {
        self.inner
            .lock()
            .map(|inner| inner.workspace.clone())
            .map_err(|_| "Device wall unavailable".to_string())
    }

    /// Applies `change` to a copy and persists it before publishing it.
    fn update(
        &self,
        change: impl FnOnce(&mut Workspace) -> Result<(), String>,
    ) -> Result<Workspace, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "Device wall unavailable".to_string())?;
        let mut candidate = inner.workspace.clone();
        change(&mut candidate)?;
        if !candidate.save(&inner.path) {
            return Err("保存失败，请重试".into());
        }
        inner.workspace = candidate.clone();
        Ok(candidate)
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GalleryMember {
    pub id: String,
    pub group: String,
    pub host_name: String,
    pub platform: String,
    pub connected_at: i64,
    pub preview: Option<String>,
    pub online: Option<bool>,
    /// `host:port` for wall entries registered from a LAN address.
    pub endpoint: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GallerySnapshot {
    pub members: Vec<GalleryMember>,
    pub groups: Vec<String>,
    pub wall_ids: Vec<String>,
    pub selected: Vec<String>,
    pub page: i32,
    pub capacity: i32,
    pub stream_resolution: i32,
    pub stream_frame_rate: i32,
    pub stream_bandwidth_mbps: i32,
}

fn snapshot(state: &AppState, workspace: &Workspace) -> GallerySnapshot {
    let directory = state.paths.cache_dir.join("thumbnails");
    let records: HashMap<String, recent_connections_store::StoredConnection> =
        recent_connections_store::list(&directory)
            .into_iter()
            .map(|stored| (stored.record.remote_id.clone(), stored))
            .collect();
    let members = workspace
        .members
        .iter()
        .map(|member| {
            let record = records.get(&member.id);
            let preview = record.and_then(|stored| {
                std::fs::read(recent_connections_store::preview_path(
                    &directory,
                    &stored.record.remote_id,
                ))
                .ok()
                .map(|bytes| cacrremote_controller::frame_image::image_base64(&bytes))
            });
            GalleryMember {
                id: member.id.clone(),
                group: member.group.clone(),
                host_name: record
                    .map(|stored| stored.record.host_name.clone())
                    .unwrap_or_default(),
                platform: record
                    .map(|stored| stored.record.platform.name().to_string())
                    .unwrap_or_default(),
                connected_at: record.map(|stored| stored.record.connected_at).unwrap_or(0),
                preview,
                online: is_remote_id(&member.id).then(|| state.host.is_online(&member.id)),
                endpoint: workspace.lan_endpoints.get(&member.id).cloned(),
            }
        })
        .collect();
    GallerySnapshot {
        members,
        groups: workspace.groups.clone(),
        wall_ids: workspace.ids(""),
        selected: workspace.selected.iter().cloned().collect(),
        page: workspace.page,
        capacity: workspace.capacity,
        stream_resolution: workspace.stream_settings.resolution,
        stream_frame_rate: workspace.stream_settings.frame_rate,
        stream_bandwidth_mbps: workspace.stream_settings.bandwidth_mbps,
    }
}

fn changed(state: &AppState, workspace: &Workspace) -> GallerySnapshot {
    snapshot(state, workspace)
}

#[tauri::command]
pub fn gallery_snapshot(state: tauri::State<'_, AppState>) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.workspace()?;
    Ok(snapshot(&state, &workspace))
}

#[tauri::command]
pub fn gallery_add(
    state: tauri::State<'_, AppState>,
    remote_id: String,
    group: String,
) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.update(|workspace| {
        if !workspace.add(&remote_id, &group) && !workspace.contains(&remote_id) {
            return Err("无法添加该设备".into());
        }
        Ok(())
    })?;
    Ok(changed(&state, &workspace))
}

#[tauri::command]
pub fn gallery_add_many(
    state: tauri::State<'_, AppState>,
    remote_ids: Vec<String>,
    group: String,
) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.update(|workspace| {
        workspace.add_many(&remote_ids, &group);
        Ok(())
    })?;
    Ok(changed(&state, &workspace))
}

#[tauri::command]
pub fn gallery_remove(
    state: tauri::State<'_, AppState>,
    remote_id: String,
    group: String,
) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.update(|workspace| {
        workspace.remove(&remote_id, &group);
        Ok(())
    })?;
    Ok(changed(&state, &workspace))
}

#[tauri::command]
pub fn gallery_forget(
    state: tauri::State<'_, AppState>,
    remote_id: String,
) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.update(|workspace| {
        workspace.forget(&remote_id);
        Ok(())
    })?;
    Ok(changed(&state, &workspace))
}

#[tauri::command]
pub fn gallery_set_groups(
    state: tauri::State<'_, AppState>,
    remote_id: String,
    groups: Vec<String>,
    extra_reserved: Vec<String>,
) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.update(|workspace| {
        let mut names = Vec::with_capacity(groups.len());
        for mut name in groups {
            if workspace.resolve_assignment_group(&mut name, &extra_reserved) != GroupNameError::Ok
            {
                return Err("分组名称无效".into());
            }
            if !name.is_empty() {
                names.push(name);
            }
        }
        if !workspace.set_groups(&remote_id, &names) {
            return Err("无法保存分组".into());
        }
        Ok(())
    })?;
    Ok(changed(&state, &workspace))
}

#[tauri::command]
pub fn gallery_rename_group(
    state: tauri::State<'_, AppState>,
    old_name: String,
    new_name: String,
    extra_reserved: Vec<String>,
) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.update(|workspace| {
        let trimmed = Workspace::trim_group_name(&new_name);
        if trimmed == old_name && workspace.has_group(&old_name) {
            return Ok(());
        }
        if workspace.validate_rename_group(&old_name, &trimmed, &extra_reserved)
            != GroupNameError::Ok
            || !workspace.rename_group(&old_name, &trimmed)
        {
            return Err("分组名称无效".into());
        }
        Ok(())
    })?;
    Ok(changed(&state, &workspace))
}

#[tauri::command]
pub fn gallery_delete_group(
    state: tauri::State<'_, AppState>,
    name: String,
) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.update(|workspace| {
        workspace.delete_group(&name);
        Ok(())
    })?;
    Ok(changed(&state, &workspace))
}

#[tauri::command]
pub fn gallery_swap(
    state: tauri::State<'_, AppState>,
    source: String,
    target: String,
    visible_ids: Vec<String>,
) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.update(|workspace| {
        workspace.swap_positions(&source, &target, &visible_ids);
        Ok(())
    })?;
    Ok(changed(&state, &workspace))
}

#[tauri::command]
pub fn gallery_select(
    state: tauri::State<'_, AppState>,
    remote_id: String,
    selected: bool,
) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.update(|workspace| {
        if selected {
            workspace.selected.insert(remote_id.clone());
        } else {
            workspace.selected.remove(&remote_id);
        }
        Ok(())
    })?;
    Ok(changed(&state, &workspace))
}

#[tauri::command]
pub fn gallery_select_all(
    state: tauri::State<'_, AppState>,
    remote_ids: Vec<String>,
    selected: bool,
) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.update(|workspace| {
        if selected {
            workspace.selected = remote_ids.iter().cloned().collect();
        } else {
            workspace.selected.clear();
        }
        Ok(())
    })?;
    Ok(changed(&state, &workspace))
}

#[tauri::command]
pub fn gallery_page(
    state: tauri::State<'_, AppState>,
    page: i32,
) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.update(|workspace| {
        workspace.page = page.max(0);
        Ok(())
    })?;
    Ok(changed(&state, &workspace))
}

#[tauri::command]
pub fn gallery_capacity(
    state: tauri::State<'_, AppState>,
    capacity: i32,
    count: i32,
) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.update(|workspace| {
        workspace.resize_page(capacity, count);
        Ok(())
    })?;
    Ok(changed(&state, &workspace))
}

#[tauri::command]
pub fn gallery_stream(
    state: tauri::State<'_, AppState>,
    resolution: i32,
    frame_rate: i32,
    bandwidth: i32,
) -> Result<GallerySnapshot, String> {
    let workspace = state.gallery.update(|workspace| {
        workspace.stream_settings = cacrremote_core::gallery::StreamSettings::from_indices(
            resolution, frame_rate, bandwidth,
        )
        .ok_or("画面设置无效")?;
        Ok(())
    })?;
    Ok(changed(&state, &workspace))
}

/// Registers a LAN endpoint and returns its wall id.
#[tauri::command]
pub fn gallery_register_endpoint(
    state: tauri::State<'_, AppState>,
    endpoint: String,
) -> Result<String, String> {
    let mut id = String::new();
    state.gallery.update(|workspace| {
        id = workspace.register_endpoint(&endpoint)?;
        Ok(())
    })?;
    Ok(id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temporary_directory(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "cacrremote-gallery-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn changes_are_persisted_across_instances() {
        let directory = temporary_directory("persist");
        let gallery = Gallery::new(&directory);
        let workspace = gallery
            .update(|workspace| {
                assert!(workspace.add("123456789", "Work"));
                Ok(())
            })
            .unwrap();
        assert_eq!(workspace.ids(""), vec!["123456789".to_string()]);

        let reloaded = Gallery::new(&directory);
        let workspace = reloaded.workspace().unwrap();
        assert_eq!(workspace.ids(""), vec!["123456789".to_string()]);
        assert_eq!(workspace.groups, vec!["Work".to_string()]);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn malformed_workspace_starts_empty_and_failed_changes_do_not_publish() {
        let directory = temporary_directory("malformed");
        std::fs::write(directory.join("deskhub.json"), "{not json").unwrap();
        let gallery = Gallery::new(&directory);
        assert!(gallery.workspace().unwrap().ids("").is_empty());

        assert_eq!(gallery.update(|_| Err("no".to_string())).unwrap_err(), "no");
        assert!(gallery.workspace().unwrap().ids("").is_empty());
        let _ = std::fs::remove_dir_all(&directory);
    }
}
