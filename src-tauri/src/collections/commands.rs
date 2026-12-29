//! What the UI can do with collections. Changes are queued and answered at
//! once; the server is told in the background.

use tauri::{AppHandle, State};

use super::{refresh, Change, Collections, CollectionsView};
use crate::{error::Result, state::AppState};

fn view(app: &AppState, store: &Collections) -> CollectionsView {
    store.view(app.settings().server_url.as_deref())
}

fn queue(
    app: AppHandle,
    state: &AppState,
    store: &Collections,
    change: Change,
) -> Result<CollectionsView> {
    store.change(change)?;
    tauri::async_runtime::spawn(async move { refresh(&app).await });
    Ok(view(state, store))
}

/// The lists as known on this computer.
#[tauri::command]
pub fn collections_get(
    state: State<'_, AppState>,
    store: State<'_, Collections>,
) -> CollectionsView {
    view(&state, &store)
}

/// Sends queued changes and reads the lists again. Offline, returns what's
/// known.
#[tauri::command]
pub async fn collections_sync(app: AppHandle) -> Result<CollectionsView> {
    use tauri::Manager;
    refresh(&app).await;
    Ok(view(&app.state::<AppState>(), &app.state::<Collections>()))
}

/// A new collection, optionally with its first game.
#[tauri::command]
pub fn collections_create(
    app: AppHandle,
    state: State<'_, AppState>,
    store: State<'_, Collections>,
    name: String,
    game_id: Option<String>,
) -> Result<CollectionsView> {
    let id = uuid::Uuid::new_v4().to_string();
    store.change(Change::Put {
        id: id.clone(),
        name: name.clone(),
    })?;
    let next = match game_id {
        Some(game_id) => Change::Add { id, game_id },
        // Already queued; repeating it changes nothing.
        None => Change::Put { id, name },
    };
    queue(app, &state, &store, next)
}

#[tauri::command]
pub fn collections_rename(
    app: AppHandle,
    state: State<'_, AppState>,
    store: State<'_, Collections>,
    id: String,
    name: String,
) -> Result<CollectionsView> {
    queue(app, &state, &store, Change::Put { id, name })
}

#[tauri::command]
pub fn collections_delete(
    app: AppHandle,
    state: State<'_, AppState>,
    store: State<'_, Collections>,
    id: String,
) -> Result<CollectionsView> {
    queue(app, &state, &store, Change::Delete { id })
}

/// Adds a game to a collection (`favourites` included) or takes it out.
#[tauri::command]
pub fn collections_set_game(
    app: AppHandle,
    state: State<'_, AppState>,
    store: State<'_, Collections>,
    id: String,
    game_id: String,
    member: bool,
) -> Result<CollectionsView> {
    let change = if member {
        Change::Add { id, game_id }
    } else {
        Change::Remove { id, game_id }
    };
    queue(app, &state, &store, change)
}
