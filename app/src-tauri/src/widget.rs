// macOS 桌面小组件的数据同步(issue #12;小组件本体见 app/widget/)
// 小组件是沙盒扩展,不能读应用数据目录里的 SQLite;这里把它要的东西算成一份小 JSON,
// 写进双方共享的 App Group 容器:~/Library/Group Containers/<APP_GROUP>/widget.json。
//
// 时机:refresh_tray(评分 / 删词 / 每 10 分钟)、加词、启动。写入是原子的(先写临时文件再 rename)。
// 主应用没法调 WidgetKit 的 reloadTimelines(Swift-only API),小组件靠快照里的到期时间点自行推算,
// 并在时间线结束(约 2 小时)时重读快照,所以评分后小组件的数字最多滞后到下一次重读。

/// 与 Entitlements.plist、widget/YiduWidget.entitlements、widget/YiduWidget.swift 保持一致
#[cfg(target_os = "macos")]
const APP_GROUP: &str = "2VS7ZAN44A.com.yidu.desktop";

#[cfg(target_os = "macos")]
mod imp {
    use super::APP_GROUP;
    use crate::db::Db;
    use anyhow::{Context, Result};
    use serde::Serialize;
    use std::path::PathBuf;

    /// 推算窗口:小组件一条时间线约 2 小时,留足余量
    const HORIZON: i64 = 24 * 3600;
    const WORDS: i64 = 12;

    #[derive(Serialize)]
    struct Word {
        lemma: String,
        phonetic: String,
        definition: String,
    }

    #[derive(Serialize)]
    struct Snapshot {
        generated_at: i64,
        due_now: i64,
        new_due_now: i64,
        new_quota: i64,
        upcoming_old: Vec<i64>,
        upcoming_new: Vec<i64>,
        total: i64,
        words: Vec<Word>,
        words_are_due: bool,
    }

    fn container() -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        Some(PathBuf::from(home).join("Library/Group Containers").join(APP_GROUP))
    }

    fn build(db: &Db, now: i64) -> Result<Snapshot> {
        let c = db.widget_counts(now, HORIZON)?;
        let due = db.review_due(now, WORDS)?;
        let words_are_due = !due.is_empty();
        let words = if words_are_due {
            due.into_iter().map(|c| Word { lemma: c.lemma, phonetic: c.phonetic, definition: c.definition }).collect()
        } else {
            db.recent_vocab(WORDS)?
                .into_iter()
                .map(|(lemma, phonetic, definition)| Word { lemma, phonetic, definition })
                .collect()
        };
        Ok(Snapshot {
            generated_at: now,
            due_now: c.due_now,
            new_due_now: c.new_due_now,
            new_quota: c.new_quota,
            upcoming_old: c.upcoming_old,
            upcoming_new: c.upcoming_new,
            total: c.total,
            words,
            words_are_due,
        })
    }

    pub fn sync(db: &Db) -> Result<()> {
        let Some(dir) = container() else { return Ok(()) };
        if !dir.exists() {
            // 正式包签了 App Group 权限,可以自己建容器(小组件首次添加前就备好数据);
            // dev 构建没签,不去碰 Group Containers(避免系统隐私弹框),等小组件扩展建好容器再写
            if tauri::is_dev() {
                return Ok(());
            }
            std::fs::create_dir_all(&dir).with_context(|| format!("创建 {}", dir.display()))?;
        }
        let json = serde_json::to_vec(&build(db, crate::db::now())?)?;
        let tmp = dir.join("widget.json.tmp");
        std::fs::write(&tmp, json)?;
        std::fs::rename(&tmp, dir.join("widget.json"))?;
        Ok(())
    }
}

/// 刷新小组件快照;失败只打日志(小组件是锦上添花,不影响主流程)
pub fn sync(app: &tauri::AppHandle) {
    #[cfg(target_os = "macos")]
    {
        use tauri::Manager;
        if let Some(st) = app.try_state::<crate::translate::AppState>() {
            if let Err(e) = imp::sync(&st.db) {
                eprintln!("[译读] 桌面小组件数据同步失败:{e:#}");
            }
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = app;
}
