//! 播放进度：同一个视频文件最多记 [`MARKS_PER_FILE`] 个位置（书签）。
//!
//! 用途有两个：
//!
//! 1. 打开文件时从最近停留的位置接着放（`last_position`）；
//! 2. 拖动过进度条之后，能回到拖动前的位置——每次跳转前都会先把当前位置记一条。
//!
//! 两笔账分开记：`last_position` 跟着播放走（每几秒更新一次，不占书签名额），
//! `marks` 只在跳转前、暂停、手工记、退出时增加。不分开的话，一次「跳到旧书签」
//! 会把跳走前的位置写成最新的书签，自动续播就跟错地方了。
//!
//! 和设置分开存（`progress.json`）：进度几秒就变一次，设置基本不动；分开写既省
//! 重复序列化，坏一份也不至于把音量、解码方式一起丢了。
//!
//! 这一层只做纯数据的增删查与落盘，不碰 mpv 也不认识界面；什么时候记、怎么
//! 续播由 `app::progress` 决定。

use anyhow::Result;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// 一个文件最多保留多少条书签。再多也翻不过来，还会把真正想回到的那几条挤下去。
pub const MARKS_PER_FILE: usize = 10;

/// 进度表里最多记多少个文件（最近用过的优先）。防止看过的片子无限往里堆。
pub const FILE_LIMIT: usize = 50;

/// 不到这个秒数就不记：片头还没看过的位置没有续播价值。
pub const MIN_POSITION: f64 = 5.0;

/// 离结尾这么近算「看完了」：不再续播，这条记录连文件一起清掉。
pub const END_MARGIN: f64 = 5.0;

/// 两个位置相差不到这个秒数就当作同一条书签。
pub const MERGE_DISTANCE: f64 = 1.0;

/// 一个位置（书签）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Bookmark {
    /// 位置（秒）。
    pub position: f64,
    /// 记下它的 Unix 秒。只用于展示「什么时候记的」，排序仍以列表顺序为准。
    #[serde(default)]
    pub updated: u64,
}

impl Bookmark {
    /// 该不该从这里续播：太靠前或快看完都不续。
    fn resumable(&self, duration: f64) -> bool {
        if !self.position.is_finite() || self.position < MIN_POSITION {
            return false;
        }
        if duration.is_finite() && duration > END_MARGIN {
            return self.position < duration - END_MARGIN;
        }
        true
    }
}

/// 一个文件的全部记录，书签里最近记的排在最前面。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FileProgress {
    /// 绝对路径。文件和它的记录是一一对应的，换路径就是另一条记录。
    pub path: PathBuf,
    /// 最近一次探测到的总时长（秒）；0 表示还不知道。
    #[serde(default)]
    pub duration: f64,
    /// 上一次实际停留的位置（秒）。自动续播看它，不占 [`MARKS_PER_FILE`] 的名额。
    ///
    /// 用 `Option` 是为了区分「从没记过」与「明确停在 0」：后者说明用户主动拖回了
    /// 开头，下次就该从 0 开始，而不是退回某条旧书签。
    #[serde(default)]
    pub last_position: Option<f64>,
    /// 最后一次更新的 Unix 秒。文件按它排序（最近看过的在前）。
    #[serde(default)]
    pub updated: u64,
    #[serde(default)]
    pub marks: Vec<Bookmark>,
}

/// 全部文件的进度记录，最近用过的文件排在最前面。
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProgressStore {
    files: Vec<FileProgress>,
}

impl ProgressStore {
    pub fn load() -> Self {
        let Some(path) = crate::settings::progress_path() else {
            return Self::default();
        };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(_) => return Self::default(),
        };
        match serde_json::from_str::<Self>(&text) {
            Ok(store) => {
                let store = store.sanitized();
                if store.files.is_empty()
                    && let Some(legacy) = parse_legacy(&text)
                {
                    // 旧版 `progress.json` 一个文件只有一条位置（`entries` 列表）：
                    // 读进来当该文件唯一的一条书签，别让升级把记录吃掉。
                    return legacy.sanitized();
                }
                store
            }
            Err(error) => {
                log_warn!("播放进度文件解析失败，按空列表处理: {error}");
                Self::default()
            }
        }
    }

    /// 给手改过的文件兜底：坏值、重复文件 / 重复位置、超量都收一收。
    fn sanitized(mut self) -> Self {
        let mut seen: Vec<PathBuf> = Vec::new();
        self.files.retain(|file| {
            if seen.contains(&file.path) {
                return false;
            }
            seen.push(file.path.clone());
            true
        });
        for file in &mut self.files {
            if !file
                .last_position
                .is_some_and(|position| position.is_finite() && position >= 0.0)
            {
                file.last_position = None;
            }
            if !file.duration.is_finite() || file.duration < 0.0 {
                file.duration = 0.0;
            }
            file.marks
                .retain(|mark| mark.position.is_finite() && mark.position >= 0.0);
            let mut kept: Vec<Bookmark> = Vec::new();
            for mark in file.marks.drain(..) {
                if kept
                    .iter()
                    .any(|other| (other.position - mark.position).abs() <= MERGE_DISTANCE)
                {
                    continue;
                }
                kept.push(mark);
            }
            kept.truncate(MARKS_PER_FILE);
            file.marks = kept;
        }
        // 既没有书签也没有停留位置的条目没有意义（老版本写过空列表）。
        self.files.retain(|file| {
            !file.marks.is_empty()
                || file
                    .last_position
                    .is_some_and(|position| position >= MIN_POSITION)
        });
        self.files.truncate(FILE_LIMIT);
        self
    }

    pub fn save(&self) {
        let Some(path) = crate::settings::progress_path() else {
            return;
        };
        if let Some(parent) = path.parent()
            && let Err(error) = std::fs::create_dir_all(parent)
        {
            log_warn!("创建进度目录失败: {error:#}");
            return;
        }
        if let Err(error) = self.write(&path) {
            log_warn!("保存播放进度失败: {error:#}");
        }
    }

    fn write(&self, path: &Path) -> Result<()> {
        let text = serde_json::to_string_pretty(self)?;
        // 与设置同一套写法：先写临时文件再改名，崩溃不会留下半截 JSON。
        let temp = path.with_extension("json.tmp");
        std::fs::write(&temp, text)?;
        std::fs::rename(&temp, path)?;
        Ok(())
    }

    /// 进度表里还有没有文件。菜单据此决定要不要显示条数。
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn files(&self) -> &[FileProgress] {
        &self.files
    }

    pub fn get(&self, path: &Path) -> Option<&FileProgress> {
        self.files.iter().find(|file| file.path == path)
    }

    /// 某个文件的书签，最近的在前。
    pub fn marks(&self, path: &Path) -> &[Bookmark] {
        self.get(path)
            .map(|file| file.marks.as_slice())
            .unwrap_or(&[])
    }

    pub fn count(&self, path: &Path) -> usize {
        self.get(path).map(|file| file.marks.len()).unwrap_or(0)
    }

    /// 该从哪一秒接着放：上一次实际停留的位置；没有就用最近的一条书签。
    pub fn resume(&self, path: &Path) -> Option<f64> {
        let file = self.get(path)?;
        let position = match file.last_position {
            Some(position) => position,
            None => file.marks.first()?.position,
        };
        Bookmark {
            position,
            updated: 0,
        }
        .resumable(file.duration)
        .then_some(position)
    }

    /// 跟着播放更新「上一次停留的位置」。不增加书签。返回 `true` 表示值得落盘。
    pub fn set_position(&mut self, path: &Path, position: f64, duration: f64) -> bool {
        if !position.is_finite() || position < 0.0 {
            return false;
        }
        let duration = if duration.is_finite() && duration > 0.0 {
            duration
        } else {
            0.0
        };
        let mut file = match self.take_file(path) {
            Some(file) => file,
            None => {
                // 停在 0 附近还值得建条目（用户可能马上接着看），但位置太靠前就没有
                // 续播价值；等真的过了 MIN_POSITION 再建。
                if position < MIN_POSITION {
                    return false;
                }
                new_file(path)
            }
        };
        let changed = match file.last_position {
            Some(previous) => (previous - position).abs() > 0.5 || file.duration != duration,
            None => true,
        };
        file.last_position = Some(position);
        if duration > 0.0 {
            file.duration = duration;
        }
        file.updated = now_secs();
        self.files.insert(0, file);
        self.files.truncate(FILE_LIMIT);
        changed
    }

    /// 记一条书签。返回 `true` 表示列表有变化、值得落盘。
    ///
    /// 与已有书签约 1 秒内视为同一条（只挪到最前），避免一次拖动松手后连着记好几次。
    /// 位置太靠前不建新记录，也不删旧的：刚打开文件时播放器会给一串 0 附近的位置，
    /// 若在这里删记录，自动续播还没落地就把用户之前的书签抹掉了。
    pub fn add_mark(&mut self, path: &Path, position: f64, duration: f64) -> bool {
        if !position.is_finite() || position < MIN_POSITION {
            return false;
        }
        let duration = if duration.is_finite() && duration > 0.0 {
            duration
        } else {
            0.0
        };
        // 看到结尾就算看完：整份记录清掉，下次重开从头放。
        if duration > END_MARGIN && position >= duration - END_MARGIN {
            return self.clear_file(path);
        }
        let mut file = self.take_file(path).unwrap_or_else(|| new_file(path));
        if duration > 0.0 {
            file.duration = duration;
        }
        if file.last_position.is_none() {
            file.last_position = Some(position);
        }
        file.marks
            .retain(|mark| (mark.position - position).abs() > MERGE_DISTANCE);
        file.marks.insert(
            0,
            Bookmark {
                position,
                updated: now_secs(),
            },
        );
        file.marks.truncate(MARKS_PER_FILE);
        file.updated = now_secs();
        self.files.insert(0, file);
        self.files.truncate(FILE_LIMIT);
        true
    }

    /// 把文件从列表里取出来（顺带保持「最近用过的在前」由调用方重新插入）。
    fn take_file(&mut self, path: &Path) -> Option<FileProgress> {
        let index = self.files.iter().position(|file| file.path == path)?;
        Some(self.files.remove(index))
    }

    /// 删掉某个位置上的一条书签。返回 `true` 表示确实删掉了。
    pub fn remove(&mut self, path: &Path, position: f64) -> bool {
        let Some(index) = self.files.iter().position(|file| file.path == path) else {
            return false;
        };
        let file = &mut self.files[index];
        let before = file.marks.len();
        file.marks
            .retain(|mark| (mark.position - position).abs() > 0.01);
        if file.marks.len() == before {
            return false;
        }
        // 书签删光了但还记着停留位置时保留条目：自动续播仍需要它。
        let empty = file.marks.is_empty()
            && !file
                .last_position
                .is_some_and(|position| position >= MIN_POSITION);
        if empty {
            self.files.remove(index);
        }
        true
    }

    /// 清掉一个文件的全部记录。返回 `true` 表示确实有东西被删。
    pub fn clear_file(&mut self, path: &Path) -> bool {
        let before = self.files.len();
        self.files.retain(|file| file.path != path);
        before != self.files.len()
    }

    pub fn clear_all(&mut self) -> bool {
        let changed = !self.files.is_empty();
        self.files.clear();
        changed
    }
}

fn new_file(path: &Path) -> FileProgress {
    FileProgress {
        path: path.to_path_buf(),
        duration: 0.0,
        last_position: None,
        updated: 0,
        marks: Vec::new(),
    }
}

/// 旧版格式（`{ "entries": [{ path, position, duration, updated }] }`）。
///
/// 第一次实现时一个文件只有一条位置；这里读成一个文件一条书签，升级时不丢数据。
fn parse_legacy(text: &str) -> Option<ProgressStore> {
    #[derive(Deserialize)]
    struct LegacyStore {
        #[serde(default)]
        entries: Vec<LegacyEntry>,
    }
    #[derive(Deserialize)]
    struct LegacyEntry {
        path: PathBuf,
        position: f64,
        #[serde(default)]
        duration: f64,
        #[serde(default)]
        updated: u64,
    }

    let legacy: LegacyStore = serde_json::from_str(text).ok()?;
    let files = legacy
        .entries
        .into_iter()
        .map(|entry| FileProgress {
            path: entry.path,
            duration: entry.duration,
            last_position: Some(entry.position),
            updated: entry.updated,
            marks: vec![Bookmark {
                position: entry.position,
                updated: entry.updated,
            }],
        })
        .collect::<Vec<_>>();
    (!files.is_empty()).then_some(ProgressStore { files })
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn path(name: &str) -> PathBuf {
        PathBuf::from(format!("e:/media/{name}.mp4"))
    }

    #[test]
    fn 同一个文件最多记十条且最新的在前() {
        let file = path("a");
        let mut store = ProgressStore::default();
        for index in 0..(MARKS_PER_FILE + 3) {
            store.add_mark(&file, index as f64 * 10.0 + 10.0, 600.0);
        }
        let marks = store.marks(&file);
        assert_eq!(marks.len(), MARKS_PER_FILE);
        assert!((marks[0].position - (MARKS_PER_FILE as f64 + 3.0) * 10.0).abs() < 0.001);
        // 最早的三条被挤掉。
        assert!(marks.iter().all(|mark| (mark.position - 10.0).abs() > 0.01));
    }

    #[test]
    fn 不同文件各自记账() {
        let mut store = ProgressStore::default();
        store.add_mark(&path("a"), 30.0, 600.0);
        store.add_mark(&path("b"), 40.0, 600.0);
        assert_eq!(store.count(&path("a")), 1);
        assert_eq!(store.count(&path("b")), 1);
        // 最近碰过的文件排最前。
        assert_eq!(store.files()[0].path, path("b"));
    }

    #[test]
    fn 一秒内的位置合并成一条() {
        let file = path("a");
        let mut store = ProgressStore::default();
        store.add_mark(&file, 30.0, 600.0);
        store.add_mark(&file, 30.4, 600.0);
        store.add_mark(&file, 30.9, 600.0);
        assert_eq!(store.count(&file), 1);
        assert!((store.marks(&file)[0].position - 30.9).abs() < 0.001);
    }

    #[test]
    fn 拖动前的旧位置仍然留着() {
        // 这正是需求：拖到 300 之后，还能回到拖动前的 100。
        let file = path("a");
        let mut store = ProgressStore::default();
        store.set_position(&file, 100.0, 600.0);
        store.add_mark(&file, 100.0, 600.0);
        store.set_position(&file, 300.0, 600.0);
        let marks = store.marks(&file);
        assert_eq!(marks.len(), 1);
        assert!((marks[0].position - 100.0).abs() < 0.001);
        assert_eq!(store.resume(&file), Some(300.0));
    }

    #[test]
    fn 跳到旧书签后自动续播仍看实际停留位置() {
        let file = path("a");
        let mut store = ProgressStore::default();
        store.set_position(&file, 300.0, 600.0);
        // 跳到 100：先记一条 300 的书签，再把停留位置改成 100。
        store.add_mark(&file, 300.0, 600.0);
        store.set_position(&file, 100.0, 600.0);
        assert_eq!(store.count(&file), 1);
        assert_eq!(
            store.resume(&file),
            Some(100.0),
            "续播跟着实际位置，不是最新书签"
        );
    }

    #[test]
    fn 太靠前不建记录快看完则整份清掉() {
        let file = path("a");
        let mut store = ProgressStore::default();
        assert!(!store.add_mark(&file, 3.0, 600.0));
        assert!(!store.set_position(&file, 3.0, 600.0));
        assert_eq!(store.count(&file), 0);

        store.set_position(&file, 30.0, 600.0);
        assert_eq!(store.resume(&file), Some(30.0));

        // 拖到结尾再退出：整份记录被当作「看完了」清掉。
        assert!(store.add_mark(&file, 598.0, 600.0));
        assert_eq!(store.count(&file), 0);
        assert_eq!(store.resume(&file), None);
    }

    #[test]
    fn 不知道时长时照常续播() {
        let file = path("a");
        let mut store = ProgressStore::default();
        store.set_position(&file, 90.0, 0.0);
        assert_eq!(store.resume(&file), Some(90.0));
        assert_eq!(store.resume(&path("b")), None);
    }

    #[test]
    fn 删除单条与清空整份() {
        let file = path("a");
        let mut store = ProgressStore::default();
        store.add_mark(&file, 30.0, 600.0);
        store.add_mark(&file, 90.0, 600.0);
        assert!(store.remove(&file, 30.0));
        assert!(!store.remove(&file, 30.0));
        assert_eq!(store.count(&file), 1);

        assert!(store.clear_file(&file));
        assert!(!store.clear_file(&file));
        assert!(store.is_empty());
    }

    #[test]
    fn 书签删光但还有停留位置时保留条目() {
        let file = path("a");
        let mut store = ProgressStore::default();
        store.set_position(&file, 120.0, 600.0);
        store.add_mark(&file, 120.0, 600.0);
        assert!(store.remove(&file, 120.0));
        assert_eq!(store.count(&file), 0);
        assert_eq!(store.resume(&file), Some(120.0), "自动续播不依赖书签");
    }

    #[test]
    fn 明确停在开头时不退回旧书签() {
        let file = path("a");
        let mut store = ProgressStore::default();
        store.set_position(&file, 100.0, 600.0);
        store.add_mark(&file, 100.0, 600.0);
        // 用户主动拖回 0 并退出：下次就该从 0 开始。
        store.set_position(&file, 0.0, 600.0);
        assert_eq!(store.resume(&file), None);
    }

    #[test]
    fn 清空全部() {
        let mut store = ProgressStore::default();
        store.add_mark(&path("a"), 30.0, 600.0);
        store.add_mark(&path("b"), 30.0, 600.0);
        assert!(store.clear_all());
        assert!(!store.clear_all());
        assert!(store.is_empty());
    }

    #[test]
    fn 负位置与nan被拒() {
        let file = path("a");
        let mut store = ProgressStore::default();
        assert!(!store.add_mark(&file, -12.0, 600.0));
        assert!(!store.add_mark(&file, f64::NAN, 600.0));
        assert!(!store.add_mark(&file, f64::INFINITY, 600.0));
        assert!(!store.set_position(&file, f64::NAN, 600.0));
        assert!(store.is_empty());
    }

    #[test]
    fn json往返保留路径位置与顺序() {
        let mut store = ProgressStore::default();
        store.set_position(&path("a"), 33.0, 600.0);
        store.add_mark(&path("a"), 30.0, 600.0);
        store.add_mark(&path("b"), 50.0, 600.0);
        let text = serde_json::to_string(&store).unwrap();
        let read: ProgressStore = serde_json::from_str(&text).unwrap();
        assert_eq!(read, store);
        assert_eq!(read.files()[0].path, path("b"));
        assert_eq!(read.count(&path("a")), 1);
        assert_eq!(read.resume(&path("a")), Some(33.0));
    }

    #[test]
    fn 读盘时收拾重复与超量() {
        let mut store = ProgressStore::default();
        for index in 0..(MARKS_PER_FILE + 3) {
            store.add_mark(&path("a"), index as f64 * 10.0 + 10.0, 600.0);
        }
        store.add_mark(&path("b"), 20.0, 600.0);
        // 手动塞重复文件，模拟手改过的 JSON。
        let duplicate = store.files()[0].clone();
        store.files.push(duplicate);
        let dirty = ProgressStore {
            files: store.files.clone(),
        }
        .sanitized();
        assert_eq!(dirty.files().len(), 2);
        let count: usize = dirty.files().iter().map(|file| file.marks.len()).sum();
        assert_eq!(count, MARKS_PER_FILE + 1);
    }

    #[test]
    fn 旧版单条格式能读成一条书签() {
        let legacy = r#"{"entries":[
            {"path":"e:/media/a.mp4","position":42.5,"duration":600.0,"updated":11},
            {"path":"e:/media/b.mp4","position":90.0}
        ]}"#;
        let store = parse_legacy(legacy).unwrap();
        assert_eq!(store.files().len(), 2);
        assert_eq!(store.resume(&path("a")), Some(42.5));
        assert_eq!(store.resume(&path("b")), Some(90.0));
        assert_eq!(store.count(&path("b")), 1);
    }
}
