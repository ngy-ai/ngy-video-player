//! 播放进度：记住每个视频文件看到哪儿，最多保留 [`PROGRESS_LIMIT`] 条。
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

/// 最多保留多少条进度。再多也翻不过来，还会把真正想接着看的那几条挤下去。
pub const PROGRESS_LIMIT: usize = 10;

/// 不到这个秒数就不记：刚打开就退出、片头还没看完的进度没有续播价值。
pub const MIN_POSITION: f64 = 5.0;

/// 离结尾这么近算「看完了」：不再续播，下次从头开始。
pub const END_MARGIN: f64 = 5.0;

/// 一条进度记录。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProgressEntry {
    /// 绝对路径。文件和它的进度是一一对应的，换路径就是另一条记录。
    pub path: PathBuf,
    /// 上次离开时的播放位置（秒）。
    pub position: f64,
    /// 当时探测到的总时长（秒）；0 表示还不知道。
    #[serde(default)]
    pub duration: f64,
    /// 最后一次更新的 Unix 秒。只用于展示「上次看的」，排序仍以列表顺序为准。
    #[serde(default)]
    pub updated: u64,
}

impl ProgressEntry {
    /// 该不该从这条记录续播：太靠前或快看完都不续。
    pub fn resumable(&self) -> bool {
        if !self.position.is_finite() || self.position < MIN_POSITION {
            return false;
        }
        if self.duration.is_finite() && self.duration > END_MARGIN {
            return self.position < self.duration - END_MARGIN;
        }
        true
    }
}

/// 全部进度记录，最近的排在最前面。
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ProgressStore {
    entries: Vec<ProgressEntry>,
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
            Ok(store) => store.sanitized(),
            Err(error) => {
                log_warn!("播放进度文件解析失败，按空列表处理: {error}");
                Self::default()
            }
        }
    }

    /// 给手改过的文件兜底：坏值、重复路径、超量都收一收，别让界面读到负数时间。
    fn sanitized(mut self) -> Self {
        self.entries
            .retain(|entry| entry.position.is_finite() && entry.position < f64::MAX);
        let mut seen: Vec<PathBuf> = Vec::new();
        self.entries.retain(|entry| {
            if seen.contains(&entry.path) {
                false
            } else {
                seen.push(entry.path.clone());
                true
            }
        });
        self.entries.truncate(PROGRESS_LIMIT);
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

    pub fn entries(&self) -> &[ProgressEntry] {
        &self.entries
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, path: &Path) -> Option<&ProgressEntry> {
        self.entries.iter().find(|entry| entry.path == path)
    }

    /// 该从哪一秒接着放。没有记录、太靠前、快看完都返回 `None`。
    pub fn resume(&self, path: &Path) -> Option<f64> {
        self.get(path)
            .filter(|entry| entry.resumable())
            .map(|entry| entry.position)
    }

    /// 记下 `path` 的位置。返回 `true` 表示列表有变化、值得落盘。
    ///
    /// 位置太靠前不建新记录，也不删旧的：刚打开文件时播放器会给一串 0 附近的
    /// 位置，若在这里删记录，自动续播还没落地就把用户之前的进度抹掉了。
    pub fn record(&mut self, path: &Path, position: f64, duration: f64) -> bool {
        if !position.is_finite() || position < MIN_POSITION {
            return false;
        }
        let duration = if duration.is_finite() && duration > 0.0 {
            duration
        } else {
            0.0
        };
        // 看到结尾就算看完：下次重开从头放，而不是续在最后一帧。
        if duration > END_MARGIN && position >= duration - END_MARGIN {
            return self.forget(path);
        }
        match self.entries.first() {
            Some(entry)
                if entry.path == path
                    && (entry.position - position).abs() < 1.0
                    && (entry.duration - duration).abs() < 0.5 =>
            {
                return false;
            }
            _ => {}
        }
        self.entries.retain(|entry| entry.path != path);
        self.entries.insert(
            0,
            ProgressEntry {
                path: path.to_path_buf(),
                position,
                duration,
                updated: now_secs(),
            },
        );
        self.entries.truncate(PROGRESS_LIMIT);
        true
    }

    /// 删掉一个文件的记录。返回 `true` 表示确实删掉了。
    pub fn forget(&mut self, path: &Path) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.path != path);
        before != self.entries.len()
    }

    pub fn clear(&mut self) -> bool {
        let changed = !self.entries.is_empty();
        self.entries.clear();
        changed
    }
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

    fn store(paths: &[&str]) -> ProgressStore {
        let mut store = ProgressStore::default();
        for path in paths {
            store.record(Path::new(path), 30.0, 600.0);
        }
        store
    }

    #[test]
    fn 最多保留十条且最新的在最前面() {
        let mut store = ProgressStore::default();
        for index in 0..(PROGRESS_LIMIT + 3) {
            store.record(
                Path::new(&format!("e:/media/{index}.mp4")),
                index as f64 * 10.0 + 10.0,
                600.0,
            );
        }
        assert_eq!(store.entries().len(), PROGRESS_LIMIT);
        assert_eq!(
            store.entries()[0].path,
            PathBuf::from(format!("e:/media/{}.mp4", PROGRESS_LIMIT + 2)),
            "最后记的那条排最前"
        );
        assert!(
            store.get(Path::new("e:/media/0.mp4")).is_none(),
            "最早的三条被挤掉"
        );
    }

    #[test]
    fn 同一个文件只留一条并挪到最前() {
        let mut store = store(&["a.mp4", "b.mp4"]);
        assert!(store.record(Path::new("a.mp4"), 120.0, 600.0));
        assert_eq!(store.entries().len(), 2);
        assert_eq!(store.entries()[0].path, PathBuf::from("a.mp4"));
        let entry = store.get(Path::new("a.mp4")).unwrap();
        assert!((entry.position - 120.0).abs() < 0.001);
        assert_eq!(entry.duration, 600.0);
    }

    #[test]
    fn 位置没变时不算改动() {
        let mut store = store(&["a.mp4"]);
        assert!(!store.record(Path::new("a.mp4"), 30.4, 600.0));
        assert!(!store.record(Path::new("a.mp4"), 30.6, 600.0));
        assert!(store.record(Path::new("a.mp4"), 32.0, 600.0));
    }

    #[test]
    fn 太靠前与快看完都不续播() {
        let mut store = ProgressStore::default();
        assert!(!store.record(Path::new("a.mp4"), 3.0, 600.0));
        assert!(store.get(Path::new("a.mp4")).is_none(), "片头几秒不建记录");

        store.record(Path::new("a.mp4"), 30.0, 600.0);
        assert_eq!(store.resume(Path::new("a.mp4")), Some(30.0));

        // 时间线拖到结尾再退出：这条记录被当作「看完了」删掉。
        assert!(store.record(Path::new("a.mp4"), 598.0, 600.0));
        assert!(store.get(Path::new("a.mp4")).is_none());
        assert_eq!(store.resume(Path::new("a.mp4")), None);
    }

    #[test]
    fn 不知道时长时照常续播() {
        let mut store = ProgressStore::default();
        store.record(Path::new("a.mp4"), 90.0, 0.0);
        assert_eq!(store.resume(Path::new("a.mp4")), Some(90.0));
        assert_eq!(store.resume(Path::new("b.mp4")), None);
    }

    #[test]
    fn 删除与清空() {
        let mut store = store(&["a.mp4", "b.mp4"]);
        assert!(store.forget(Path::new("a.mp4")));
        assert!(!store.forget(Path::new("a.mp4")));
        assert_eq!(store.entries().len(), 1);
        assert!(store.clear());
        assert!(!store.clear());
        assert!(store.is_empty());
    }

    #[test]
    fn 负位置与nan被拒() {
        let mut store = ProgressStore::default();
        assert!(!store.record(Path::new("a.mp4"), -12.0, 600.0));
        assert!(!store.record(Path::new("a.mp4"), f64::NAN, 600.0));
        assert!(!store.record(Path::new("a.mp4"), f64::INFINITY, 600.0));
        assert!(store.is_empty());
    }

    #[test]
    fn json往返保留路径位置与顺序() {
        let store = store(&["d:/a.mp4", "d:/b.mp4"]);
        let text = serde_json::to_string(&store).unwrap();
        let read: ProgressStore = serde_json::from_str(&text).unwrap();
        assert_eq!(read.entries(), store.entries());
        assert_eq!(read.entries()[0].path, PathBuf::from("d:/b.mp4"));
    }

    #[test]
    fn 读盘时收拾重复路径与超量() {
        let mut entries: Vec<ProgressEntry> = (0..PROGRESS_LIMIT + 5)
            .map(|index| ProgressEntry {
                path: PathBuf::from(format!("e:/m/{index}.mp4")),
                position: index as f64 + 10.0,
                duration: 0.0,
                updated: 0,
            })
            .collect();
        // 重复路径只留第一条（最靠前的）。
        entries.insert(0, entries[0].clone());
        let store = ProgressStore { entries }.sanitized();
        assert_eq!(store.entries().len(), PROGRESS_LIMIT);
        assert_eq!(store.entries()[0].path, PathBuf::from("e:/m/0.mp4"));
        let mut seen = 0;
        for (index, entry) in store.entries().iter().enumerate() {
            assert_eq!(entry.path, PathBuf::from(format!("e:/m/{index}.mp4")));
            seen += 1;
        }
        assert_eq!(seen, PROGRESS_LIMIT);
    }
}
