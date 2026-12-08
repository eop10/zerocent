//! Нативное меню (6.7, 7.2.4): macOS — «О программе ZeroCent» (версия,
//! Apache-2.0, `unsigned build`, ссылка на PRIVACY.md), «Настройки…» ⌘,,
//! Hide / Hide Others / Show All, «Выход» ⌘Q; Правка для полей ввода.
//! Не-macOS — минимальное меню (Настройки, Выход), без macOS-специфики.

#[cfg(target_os = "macos")]
use tauri::menu::{AboutMetadata, SubmenuBuilder};
use tauri::menu::{MenuBuilder, MenuItem};
use tauri::{AppHandle, Emitter};

/// «Настройки…» / «Settings…» ⌘,: общий пункт для всех платформ.
fn settings_item(app: &AppHandle, is_en: bool) -> tauri::Result<MenuItem<tauri::Wry>> {
    let label = if is_en {
        "Settings…"
    } else {
        "Настройки…"
    };
    MenuItem::with_id(app, "settings", label, true, Some("CmdOrCtrl+,"))
}

pub fn build(app: &AppHandle, lang: &str) -> tauri::Result<()> {
    let is_en = lang == "en";
    let settings = settings_item(app, is_en)?;

    #[cfg(target_os = "macos")]
    let menu = {
        let about = AboutMetadata {
            name: Some("ZeroCent".into()),
            version: Some(env!("CARGO_PKG_VERSION").into()),
            copyright: Some(
                if is_en {
                    "© 2026 Egor Prisaznyj. Apache-2.0"
                } else {
                    "© 2026 Егор Присяжный. Apache-2.0"
                }
                .into(),
            ),
            license: Some("Apache-2.0".into()),
            // «unsigned build» — не создаём ложного впечатления подписи (7.2.3).
            comments: Some(
                if is_en {
                    "unsigned build · offline, no data collection"
                } else {
                    "unsigned build · офлайн, без сбора данных"
                }
                .into(),
            ),
            website: Some("https://github.com/eop10/zerocent/blob/main/PRIVACY.md".into()),
            website_label: Some("PRIVACY.md".into()),
            ..Default::default()
        };
        let app_menu = SubmenuBuilder::new(app, "ZeroCent")
            .about(Some(about))
            .separator()
            .item(&settings)
            .separator()
            .hide()
            .hide_others()
            .show_all()
            .separator()
            .quit()
            .build()?;
        // Правка / Edit: копирование/вставка/выделение в полях ввода (редактор строя).
        let edit_title = if is_en { "Edit" } else { "Правка" };
        let edit = SubmenuBuilder::new(app, edit_title)
            .cut()
            .copy()
            .paste()
            .select_all()
            .build()?;
        MenuBuilder::new(app).item(&app_menu).item(&edit).build()?
    };

    #[cfg(not(target_os = "macos"))]
    let menu = MenuBuilder::new(app)
        .item(&settings)
        .separator()
        .quit()
        .build()?;

    app.set_menu(menu)?;
    Ok(())
}

/// Подключает обработчик событий меню один раз в setup.
pub fn attach_handler(app: &AppHandle) {
    app.on_menu_event(|app, event| {
        if event.id().as_ref() == "settings" {
            // ⌘, из меню: лист настроек открывает UI (6.7); аудио не трогаем.
            let _ = app.emit("menu-settings", ());
        }
    });
}
