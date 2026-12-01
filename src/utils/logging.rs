//! 日志设施（← main.py::DailyRotatingFileHandler + gui.py::TextHandler）
//!
//! - 文件通道：**当天**日志写 `log/debug.log`（DEBUG 级别，UTF-8）。
//!   检测到跨天时（程序启动时、或程序一直开着但过了零点），把旧的
//!   `debug.log` 按「日志内容里的日期」归档为 `log/YYYYMMDD.log`，
//!   再新建当天的 `debug.log`。**只保留最近 30 天的日期归档**，更早的
//!   自动删除；`debug.log` 本身永不删除。
//!   - 程序通常不会一直开着，所以核心是「启动时比对 debug.log 里的日期
//!     与今天」；同时也保留运行中跨天的检测，两条路径共用同一套归档逻辑。
//! - GUI 通道：默认 INFO，可切 DEBUG；通过 sink 回调回传主线程（级别 + 已格式化文本）。
//!   面板有行数上限，避免 TextBuffer 无限增长拖慢窗口（只裁显示，文件仍完整）。
//! - 两个通道格式一致：`%(asctime)s - %(levelname)s - %(message)s`。

// set_gui_level/set_gui_sink 等由 GUI 日志面板（里程碑 6）启用
#![allow(dead_code)]

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Mutex;

use chrono::{Duration, Local, NaiveDate};
use log::{Level, LevelFilter, Log, Metadata, Record};

const LOG_DIR: &str = "log";
const LOG_FILE: &str = "debug.log";
/// 日期归档保留天数：**含当天**。例如今天是 11-19，则保留 10-21 ~ 11-19 共 30 天。
const RETENTION_DAYS: i64 = 30;
/// 从日志尾部读取多少字节来推断归档日期（够覆盖最后若干行即可）。
const TAIL_BYTES: u64 = 64 * 1024;

type GuiSink = Box<dyn Fn(Level, String) + Send + Sync>;

struct FileState {
    dir: PathBuf,
    /// 始终指向 `log/debug.log`（当天日志）。
    path: PathBuf,
    file: Option<File>,
    /// 当前 `debug.log` 归属的日期。Some 表示已确认；None 表示尚未检查。
    current_date: Option<NaiveDate>,
}

struct DailyLogger {
    state: Mutex<FileState>,
    /// GUI 通道级别：0=Off,1=Error,2=Warn,3=Info,4=Debug,5=Trace
    gui_level: AtomicU8,
    gui_sink: Mutex<Option<GuiSink>>,
}

static LOGGER: DailyLogger = DailyLogger {
    state: Mutex::new(FileState {
        dir: PathBuf::new(),
        path: PathBuf::new(),
        file: None,
        current_date: None,
    }),
    gui_level: AtomicU8::new(3),
    gui_sink: Mutex::new(None),
};

fn level_num(level: Level) -> u8 {
    match level {
        Level::Error => 1,
        Level::Warn => 2,
        Level::Info => 3,
        Level::Debug => 4,
        Level::Trace => 5,
    }
}

fn filter_num(filter: LevelFilter) -> u8 {
    match filter {
        LevelFilter::Off => 0,
        LevelFilter::Error => 1,
        LevelFilter::Warn => 2,
        LevelFilter::Info => 3,
        LevelFilter::Debug => 4,
        LevelFilter::Trace => 5,
    }
}

fn filter_from_num(n: u8) -> LevelFilter {
    match n {
        1 => LevelFilter::Error,
        2 => LevelFilter::Warn,
        3 => LevelFilter::Info,
        4 => LevelFilter::Debug,
        5 => LevelFilter::Trace,
        _ => LevelFilter::Off,
    }
}

/// 对应 Python `logging.Formatter("%(asctime)s - %(levelname)s - %(message)s")`：
/// asctime 默认格式 `2026-10-20 10:41:05,123`。
fn format_line(record: &Record) -> String {
    format_line_with(Local::now(), record.level(), &record.args().to_string())
}

fn format_line_with(now: chrono::DateTime<Local>, level: Level, msg: &str) -> String {
    format!(
        "{},{:03} - {} - {}",
        now.format("%Y-%m-%d %H:%M:%S"),
        now.timestamp_subsec_millis(),
        level,
        msg
    )
}

fn lock_unpoisoned<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// 解析日志行开头的 `YYYY-MM-DD`（对应 asctime 的前 10 字符）。
fn parse_line_date(line: &str) -> Option<NaiveDate> {
    let line = line.trim_start();
    if line.len() < 10 {
        return None;
    }
    NaiveDate::parse_from_str(&line[..10], "%Y-%m-%d").ok()
}

/// 解析归档文件名里的日期：`20261118.log` → 2026-11-18。
/// 兼容重名时加的后缀 `20261118_1.log`（只为极端情况兜底）。
fn date_from_archive_name(name: &str) -> Option<NaiveDate> {
    let stem = name.strip_suffix(".log")?;
    let digits = stem.split('_').next().unwrap_or(stem);
    if digits.len() != 8 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    NaiveDate::parse_from_str(digits, "%Y%m%d").ok()
}

/// 读取 `debug.log` 尾部，取**最后一条**带日期的日志行作为该文件的归属日期。
/// 只读尾部 64KB，避免大文件全量读入。
fn date_from_log_content(path: &Path) -> Option<NaiveDate> {
    use std::io::{Read, Seek, SeekFrom};
    let mut f = File::open(path).ok()?;
    let len = f.metadata().ok()?.len();
    if len == 0 {
        return None;
    }
    let read_len = len.min(TAIL_BYTES);
    f.seek(SeekFrom::End(-(read_len as i64))).ok()?;
    let mut buf = vec![0u8; read_len as usize];
    f.read_exact(&mut buf).ok()?;
    let text = String::from_utf8_lossy(&buf);
    for line in text.lines().rev() {
        if let Some(d) = parse_line_date(line) {
            return Some(d);
        }
    }
    None
}

/// 文件内容读不到日期时的兜底：用文件最后修改时间（本地时区）的日期。
fn date_from_mtime(path: &Path) -> Option<NaiveDate> {
    let modified = fs::metadata(path).ok()?.modified().ok()?;
    Some(chrono::DateTime::<Local>::from(modified).date_naive())
}

/// 决定 `debug.log` 归档时该用哪个日期：内容优先，mtime 兜底。
fn archive_date_for(path: &Path) -> Option<NaiveDate> {
    date_from_log_content(path).or_else(|| date_from_mtime(path))
}

/// 归档目标路径。若同名已存在（时钟回拨等极端情况），追加 `_1`、`_2` 避免覆盖。
fn unique_archive_path(dir: &Path, date: NaiveDate) -> PathBuf {
    let base = date.format("%Y%m%d").to_string();
    let mut path = dir.join(format!("{base}.log"));
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("{base}_{n}.log"));
        n += 1;
    }
    path
}

/// 把磁盘上现存的 `debug.log` 重命名为日期归档（空文件跳过，不产生垃圾归档）。
fn archive_debug_log(state: &FileState, date: NaiveDate) {
    if !state.path.exists() {
        return;
    }
    if fs::metadata(&state.path).map(|m| m.len()).unwrap_or(0) == 0 {
        return;
    }
    let dest = unique_archive_path(&state.dir, date);
    if let Err(e) = fs::rename(&state.path, &dest) {
        // 不能走 log!（会递归回本模块），只在 stderr 留痕。
        eprintln!(
            "[log] 归档日志失败 {} -> {}: {}",
            state.path.display(),
            dest.display(),
            e
        );
    }
}

/// 程序启动（或首次使用前）调用：若磁盘已有 `debug.log` 且里面的日志不是今天的，
/// 就按内容日期归档掉，让接下来新建的 `debug.log` 只装今天的日志。
/// 同一天重复启动则原样保留、直接追加。
fn archive_existing_debug_log(state: &FileState, today: NaiveDate) {
    if !state.path.exists() {
        return;
    }
    if fs::metadata(&state.path).map(|m| m.len()).unwrap_or(0) == 0 {
        return;
    }
    if let Some(d) = archive_date_for(&state.path) {
        if d < today {
            archive_debug_log(state, d);
        }
        // d == today：同一天重开，保留并追加；d > today（时钟回拨）：也不归档，
        // 新日志继续写今天的 debug.log，等日期追上后再按内容日期归档。
    }
}

/// 删除早于保留窗口的日期归档。窗口 = [today-(RETENTION_DAYS-1), today]，
/// 即含今天共 RETENTION_DAYS 天。`debug.log` 和其它非归档文件一律不动。
fn cleanup_old_archives(dir: &Path, today: NaiveDate) {
    let cutoff = today - Duration::days(RETENTION_DAYS - 1);
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return,
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if let Some(d) = date_from_archive_name(&name) {
            if d < cutoff {
                if let Err(e) = fs::remove_file(entry.path()) {
                    eprintln!("[log] 清理过期日志失败 {name}: {e}");
                }
            }
        }
    }
}

impl DailyLogger {
    /// 确保 `debug.log` 属于今天；必要时归档旧文件、新建当天文件、清理过期归档。
    ///
    /// 两条触发路径共用此函数：
    /// 1. `init()` 启动时调一次——覆盖「程序非长期运行，上次归档日期是前几天」；
    /// 2. 每次 `write_line()` 调一次——覆盖「程序一直开着跨过零点」。
    /// 正常写入时只是一次加锁 + 日期比较，开销可忽略。
    fn ensure_today(&self) {
        let today = Local::now().date_naive();
        let mut state = lock_unpoisoned(&self.state);
        if state.dir.as_os_str().is_empty() {
            return; // 未初始化
        }
        // 日期正确且句柄已开 → 直接返回；其余情况（跨天、首次、句柄意外丢失）都要重开。
        let need_reopen = match state.current_date {
            Some(d) if d == today => state.file.is_none(),
            Some(d) => {
                // 运行中跨天：先释放写句柄再归档，避免 Windows 文件占用导致 rename 失败
                if let Some(mut f) = state.file.take() {
                    let _ = f.flush();
                }
                archive_debug_log(&state, d);
                true
            }
            None => {
                // 首次使用：关掉可能由测试/外部预置的句柄，再按内容日期归档旧文件
                if let Some(mut f) = state.file.take() {
                    let _ = f.flush();
                }
                archive_existing_debug_log(&state, today);
                true
            }
        };
        if !need_reopen {
            return;
        }
        state.file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&state.path)
            .ok();
        state.current_date = Some(today);
        cleanup_old_archives(&state.dir, today);
    }

    /// 写入一行：先确保当天文件就位，再追加到 `debug.log`。
    fn write_line(&self, line: &str) {
        self.ensure_today();
        let mut state = lock_unpoisoned(&self.state);
        if let Some(f) = state.file.as_mut() {
            let _ = writeln!(f, "{}", line);
            let _ = f.flush();
        }
    }

    /// 当前日志文件大小（字节）；文件不存在/不可读时为 0。
    fn file_size(&self) -> u64 {
        let state = lock_unpoisoned(&self.state);
        if state.path.as_os_str().is_empty() {
            return 0;
        }
        fs::metadata(&state.path).map(|m| m.len()).unwrap_or(0)
    }

    /// 当前日志文件路径（未初始化时为空路径）。
    fn file_path(&self) -> PathBuf {
        lock_unpoisoned(&self.state).path.clone()
    }

    /// 日志目录（未初始化时为空路径）。
    fn dir(&self) -> PathBuf {
        lock_unpoisoned(&self.state).dir.clone()
    }

    /// 文件通道是否成功打开（供 GUI 提示「日志不可写」）。
    fn ready(&self) -> bool {
        lock_unpoisoned(&self.state).file.is_some()
    }

    /// 手动清空日志：截断当天 `debug.log`，保留文件本身与句柄，后续日志继续写入。
    ///
    /// 先释放 append 句柄再以 truncate 方式重开，避免 Windows 上文件占用导致
    /// 截断失败；清完后重新以 append 持有，不影响后续写入。日期归档文件不动。
    fn clear_log(&self) -> std::io::Result<()> {
        let mut state = lock_unpoisoned(&self.state);
        if state.path.as_os_str().is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "日志尚未初始化",
            ));
        }
        if let Some(mut f) = state.file.take() {
            let _ = f.flush();
        }
        // 截断（create 保证文件存在）
        let f = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&state.path)?;
        drop(f);
        state.file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&state.path)
            .ok();
        Ok(())
    }
}

impl Log for DailyLogger {
    fn enabled(&self, metadata: &Metadata) -> bool {
        // 文件通道 DEBUG 级别（根 logger max_level = Debug）
        metadata.level() <= Level::Debug
    }

    fn log(&self, record: &Record) {
        if !self.enabled(record.metadata()) {
            return;
        }
        self.write_line(&format_line(record));

        let lvl = record.level();
        let lvl_n = level_num(lvl);
        if lvl_n <= self.gui_level.load(Ordering::Relaxed) {
            let sink = lock_unpoisoned(&self.gui_sink);
            if let Some(cb) = sink.as_ref() {
                cb(lvl, format_line(record));
            }
        }
    }

    fn flush(&self) {
        let mut state = lock_unpoisoned(&self.state);
        if let Some(f) = state.file.as_mut() {
            let _ = f.flush();
        }
    }
}

/// 初始化全局日志（当天 `debug.log` + 日期归档 + GUI sink 通道）。
///
/// `base_dir` = exe 所在目录，日志写入 `base_dir/log/`。初始化时会先做一次
/// 「归档旧 debug.log + 清理 30 天前归档」，再打开当天的 `debug.log`。
/// 初始化前产生的日志仅进 GUI 通道（文件通道为空实现）。
pub fn init(base_dir: &Path) -> Result<(), log::SetLoggerError> {
    let dir = base_dir.join(LOG_DIR);
    let _ = fs::create_dir_all(&dir);
    let path = dir.join(LOG_FILE);

    {
        let mut state = lock_unpoisoned(&LOGGER.state);
        state.dir = dir;
        state.path = path;
        state.file = None;
        state.current_date = None;
    }
    // 启动时立即归档旧日志（程序非长期运行的关键），再打开当天文件。
    LOGGER.ensure_today();

    log::set_max_level(LevelFilter::Debug);
    log::set_logger(&LOGGER)
}

/// 当前日志文件大小（字节），用于面板显示「当前体积」。
pub fn log_file_size() -> u64 {
    LOGGER.file_size()
}

/// 当前日志文件完整路径（供「导出日志」使用）。
pub fn log_file_path() -> PathBuf {
    LOGGER.file_path()
}

/// 日志目录（供「打开日志目录」使用）。
pub fn log_dir() -> PathBuf {
    LOGGER.dir()
}

/// 文件通道是否成功打开。不可写时 GUI 会提示一次，避免「装完却没日志」。
pub fn file_log_ready() -> bool {
    LOGGER.ready()
}

/// 手动清空当天日志文件（截断 `debug.log`，保留文件与句柄，不动日期归档）。
pub fn clear_log_file() -> std::io::Result<()> {
    LOGGER.clear_log()
}

/// 设置 GUI 日志通道级别（默认 INFO）。
pub fn set_gui_level(level: LevelFilter) {
    LOGGER.gui_level.store(filter_num(level), Ordering::Relaxed);
}

/// 当前 GUI 日志通道级别。
pub fn gui_level() -> LevelFilter {
    filter_from_num(LOGGER.gui_level.load(Ordering::Relaxed))
}

/// 注册 GUI 日志 sink（级别过滤后回调，参数为级别与完整格式化行）。
/// 由 GUI 在启动时调用；回调内负责线程安全地转投主循环。
pub fn set_gui_sink<F>(sink: F)
where
    F: Fn(Level, String) + Send + Sync + 'static,
{
    *lock_unpoisoned(&LOGGER.gui_sink) = Some(Box::new(sink));
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Local, NaiveDate};

    /// 行格式必须与 Python logging.Formatter 默认 asctime 一致：
    /// `2026-10-20 10:41:05,123 - INFO - 消息`
    #[test]
    fn format_line_matches_python_asctime() {
        let line = format_line_with(Local::now(), Level::Info, "启动测试");
        // 头部 19 字符必须是可解析的日期时间
        chrono::NaiveDateTime::parse_from_str(&line[..19], "%Y-%m-%d %H:%M:%S").unwrap();
        // 毫秒以逗号开头且固定 3 位（Python asctime 用逗号 + %03d）
        assert!(line[19..23].starts_with(','), "毫秒格式错误: {line:?}");
        assert!(line.ends_with(" - INFO - 启动测试"));
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "sks_log_test_{name}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// 构造一个指向临时目录的独立 logger（不触碰全局 LOGGER）。
    fn test_logger(dir: &Path, current_date: Option<NaiveDate>) -> DailyLogger {
        DailyLogger {
            state: Mutex::new(FileState {
                dir: dir.to_path_buf(),
                path: dir.join(LOG_FILE),
                file: None,
                current_date,
            }),
            gui_level: AtomicU8::new(3),
            gui_sink: Mutex::new(None),
        }
    }

    fn line_on(date: NaiveDate, msg: &str) -> String {
        format!("{} 10:00:00,123 - INFO - {msg}", date.format("%Y-%m-%d"))
    }

    #[test]
    fn archive_name_parsing() {
        let d = NaiveDate::from_ymd_opt(2026, 11, 18).unwrap();
        assert_eq!(date_from_archive_name("20261118.log"), Some(d));
        assert_eq!(date_from_archive_name("20261118_1.log"), Some(d));
        assert_eq!(date_from_archive_name("debug.log"), None);
        assert_eq!(date_from_archive_name("2026-11-18.log"), None);
        assert_eq!(date_from_archive_name("20261118.txt"), None);
        assert_eq!(date_from_archive_name("20261301.log"), None); // 非法日期
    }

    /// 归档日期取最后一条日志行的日期，而不是第一行。
    #[test]
    fn date_from_content_uses_last_timestamp() {
        let dir = temp_dir("content");
        let p = dir.join(LOG_FILE);
        fs::write(
            &p,
            "2026-11-17 08:00:00,000 - INFO - a\n2026-11-18 09:00:00,000 - INFO - b\n",
        )
        .unwrap();
        assert_eq!(
            date_from_log_content(&p),
            NaiveDate::from_ymd_opt(2026, 11, 18)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 核心场景：程序非长期运行，上次写的是昨天的日志，今天启动应归档昨天并新建 debug.log。
    #[test]
    fn startup_archives_yesterday_and_opens_fresh_debug_log() {
        let dir = temp_dir("startup_roll");
        let today = Local::now().date_naive();
        let yesterday = today - Duration::days(1);
        let debug = dir.join(LOG_FILE);
        fs::write(&debug, format!("{}\n", line_on(yesterday, "昨天的日志"))).unwrap();

        let logger = test_logger(&dir, None);
        logger.ensure_today();

        let archived = dir.join(format!("{}.log", yesterday.format("%Y%m%d")));
        assert!(archived.exists(), "昨天的日志应归档为日期文件");
        assert!(
            fs::read_to_string(&archived).unwrap().contains("昨天的日志"),
            "归档内容应保留"
        );
        assert!(debug.exists(), "应新建当天的 debug.log");
        assert_eq!(fs::read_to_string(&debug).unwrap(), "", "新 debug.log 应为新建空文件");

        logger.write_line(&line_on(today, "今天第一行"));
        assert!(fs::read_to_string(&debug).unwrap().contains("今天第一行"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// 跨天仍未归档的例子（隔了 3 天再打开）：按内容日期命名，而不是按「昨天」。
    #[test]
    fn gap_days_archive_by_content_date() {
        let dir = temp_dir("gap_roll");
        let today = Local::now().date_naive();
        let three_days_ago = today - Duration::days(3);
        let debug = dir.join(LOG_FILE);
        fs::write(&debug, format!("{}\n", line_on(three_days_ago, "三天前的日志"))).unwrap();

        let logger = test_logger(&dir, None);
        logger.ensure_today();
        assert!(dir
            .join(format!("{}.log", three_days_ago.format("%Y%m%d")))
            .exists());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 同一天重复启动：不归档、直接追加。
    #[test]
    fn same_day_restart_appends_without_archiving() {
        let dir = temp_dir("same_day");
        let today = Local::now().date_naive();
        let debug = dir.join(LOG_FILE);
        fs::write(&debug, format!("{}\n", line_on(today, "早上"))).unwrap();

        let logger = test_logger(&dir, None);
        logger.ensure_today();
        logger.write_line(&line_on(today, "下午"));

        let content = fs::read_to_string(&debug).unwrap();
        assert!(content.contains("早上"));
        assert!(content.contains("下午"));
        let names: Vec<String> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec![LOG_FILE.to_string()], "同一天不该产生归档文件");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 程序一直开着跨过零点：下一次写入时归档旧的、写进新的 debug.log。
    #[test]
    fn roll_on_date_change_while_running() {
        let dir = temp_dir("running_roll");
        let today = Local::now().date_naive();
        let yesterday = today - Duration::days(1);
        fs::write(
            dir.join(LOG_FILE),
            format!("{}\n", line_on(yesterday, "跨天前")),
        )
        .unwrap();

        // 模拟 logger 已持有昨天的文件状态
        let logger = test_logger(&dir, Some(yesterday));
        logger.write_line(&line_on(today, "跨天后"));

        assert!(dir
            .join(format!("{}.log", yesterday.format("%Y%m%d")))
            .exists());
        assert!(fs::read_to_string(dir.join(LOG_FILE))
            .unwrap()
            .contains("跨天后"));
        let _ = fs::remove_dir_all(&dir);
    }

    /// 30 天保留：窗口边界（30 天前含当天）保留，31 天前删除，debug.log 永不删。
    #[test]
    fn retention_deletes_old_archives_only() {
        let dir = temp_dir("retention");
        let today = Local::now().date_naive();
        let too_old = today - Duration::days(RETENTION_DAYS); // 31 天前 → 删
        let boundary = today - Duration::days(RETENTION_DAYS - 1); // 30 天前 → 留
        let recent = today - Duration::days(1); // 昨天 → 留
        for (d, tag) in [(too_old, "too_old"), (boundary, "boundary"), (recent, "recent")] {
            fs::write(dir.join(format!("{}.log", d.format("%Y%m%d"))), tag).unwrap();
        }
        fs::write(dir.join(LOG_FILE), "today").unwrap();

        cleanup_old_archives(&dir, today);

        assert!(!dir
            .join(format!("{}.log", too_old.format("%Y%m%d")))
            .exists(), "超过 30 天的归档应删除");
        assert!(dir
            .join(format!("{}.log", boundary.format("%Y%m%d")))
            .exists(), "窗口边界的归档应保留");
        assert!(dir
            .join(format!("{}.log", recent.format("%Y%m%d")))
            .exists());
        assert!(dir.join(LOG_FILE).exists(), "debug.log 永不删除");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 手动清空：截断当天 debug.log 为 0 字节、文件仍在、句柄仍可继续写，归档不受影响。
    #[test]
    fn clear_log_truncates_and_keeps_writing() {
        let dir = temp_dir("clear");
        let today = Local::now().date_naive();
        let logger = test_logger(&dir, Some(today));
        logger.write_line("before clear");
        assert!(logger.file_size() > 0);
        logger.clear_log().unwrap();
        assert_eq!(logger.file_size(), 0, "清空后应为 0 字节");
        assert!(dir.join(LOG_FILE).exists(), "文件本身应保留");
        logger.write_line("after clear");
        assert_eq!(
            fs::read_to_string(dir.join(LOG_FILE)).unwrap(),
            "after clear\n"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// 路径 / 目录 / 大小 / 可写状态供 UI 管理入口使用。
    #[test]
    fn management_queries() {
        let dir = temp_dir("queries");
        let today = Local::now().date_naive();
        let logger = test_logger(&dir, Some(today));
        assert_eq!(logger.file_path(), dir.join(LOG_FILE));
        assert_eq!(logger.dir(), dir);
        assert!(!logger.ready(), "ensure_today 之前尚未打开文件");
        logger.write_line("x");
        assert!(logger.ready(), "写入后文件通道应可写");
        assert!(logger.file_size() > 0);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 未初始化的 logger 清空应明确报错，而不是悄悄成功。
    #[test]
    fn clear_uninitialized_errors() {
        let logger = DailyLogger {
            state: Mutex::new(FileState {
                dir: PathBuf::new(),
                path: PathBuf::new(),
                file: None,
                current_date: None,
            }),
            gui_level: AtomicU8::new(3),
            gui_sink: Mutex::new(None),
        };
        assert!(logger.clear_log().is_err());
        assert!(!logger.ready());
    }

    /// GUI 通道默认 INFO、可切 DEBUG，按级别过滤。
    #[test]
    fn gui_level_filter_roundtrip() {
        // 注意：GUI level 为进程级全局，测试串行假设（cargo test 各测试独立进程运行）
        set_gui_level(LevelFilter::Debug);
        assert_eq!(gui_level(), LevelFilter::Debug);
        set_gui_level(LevelFilter::Info);
        assert_eq!(gui_level(), LevelFilter::Info);
    }
}
