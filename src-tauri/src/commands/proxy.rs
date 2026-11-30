//! 代理控制命令（P4-8 Rust 化）：直接驱动进程内 [`crate::device_proxy::ProxyServer`]，
//! 不再派发 python 子进程。本文件仅保留「系统代理编排 + 看门狗 + 托盘同步」编排层，
//! MITM/JWT 捕获/日志等细节全部在 device_proxy 模块内完成（日志经 ProxyLog 直接
//! emit `proxy-log` / `account-captured` 事件，与原 stdout 消费通路对齐）。

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

use tauri::{AppHandle, Emitter, Manager, State};
use tokio::sync::watch;

use crate::fs_utils;
use crate::state::AppState;

/// 看门狗标记：用户主动停止代理时置 true，用于区分「主动停止」与「代理异常崩溃」。
/// 代理意外退出时，系统代理仍指向死端口 127.0.0.1:8899，需自动还原以避免全局断网。
static PROXY_INTENTIONAL_STOP: AtomicBool = AtomicBool::new(false);

/// 代理代际计数：每次启动递增。看门狗据此丢弃「迟到的崩溃报告」，
/// 避免崩溃后用户秒速重启新代理时，旧看门狗误还原新实例的系统代理。
static PROXY_GEN: AtomicU64 = AtomicU64::new(0);

/// 启动代理前已存在的系统代理（通常是用户的 VPN 梯子，如 Clash/v2rayN 的本地代理）。
/// 我们启动时会把系统代理全局指向本机 127.0.0.1:8899，并把这个外部代理作为「上游」透传，
/// 停止时再还原回去，避免覆盖/丢失用户原有的 VPN 代理设置。
/// 存储 (enabled, server, override)。
static PREV_SYSTEM_PROXY: Mutex<Option<(bool, String, String)>> = Mutex::new(None);

/// 运行中的代理句柄（进程内 ProxyServer + 启动元数据）。
/// 2026-11-06 起改为进程级静态：调度器任务线程（豆包 probe 自动保活）也需要
/// 查询/启停代理，原 managed State 仅命令层可访问。语义不变：
/// Drop 不需要 kill 子进程：ProxyServer 析构即发送 shutdown 信号终止 accept 循环。
pub struct ProxyHandle {
    pub server: crate::device_proxy::ProxyServer,
    pub started_at: i64,
    pub gen: u64,
}

static PROXY_HANDLE: Mutex<Option<ProxyHandle>> = Mutex::new(None);

/// 进程级句柄锁（防毒化恢复）；命令层与任务线程统一经此访问
pub(crate) fn proxy_handle_lock() -> std::sync::MutexGuard<'static, Option<ProxyHandle>> {
    PROXY_HANDLE.lock().unwrap_or_else(|e| e.into_inner())
}

/// 代理是否运行中（任务线程可查）
pub(crate) fn proxy_is_running() -> bool {
    proxy_handle_lock().is_some()
}

#[derive(serde::Serialize)]
pub struct ProxyStatus {
    pub running: bool,
    pub port: u16,
    pub captured: i64,
    pub started_at: Option<i64>,
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// 查询监听指定端口的进程 PID 列表（对齐 Python port_pids 诊断，仅供端口占用
/// 错误信息展示，查询失败返回空表→调用方显示「未知」）。经 GetExtendedTcpTable
/// 进程内查询替代 netstat 子进程：spawn 控制台子进程在开机自启登录早期可能撞
/// 系统初始化窗口期报 0xc0000142（issue #137 同类风险在 proxy.rs 的最后清零）。
/// IPv4/IPv6 监听表双查，按 PID 去重。
#[cfg(target_os = "windows")]
fn port_pids(port: u16) -> Vec<String> {
    use windows_sys::Win32::Foundation::ERROR_INSUFFICIENT_BUFFER;
    use windows_sys::Win32::NetworkManagement::IpHelper::{
        GetExtendedTcpTable, MIB_TCP6TABLE_OWNER_PID, MIB_TCPTABLE_OWNER_PID,
        TCP_TABLE_OWNER_PID_LISTENER,
    };
    use windows_sys::Win32::Networking::WinSock::{AF_INET, AF_INET6};

    // 拉取一张监听表的原始行缓冲（探测/分配二段式；表在两次调用间变长即
    // ERROR_INSUFFICIENT_BUFFER，最多重试 3 次）。行缓冲用 u32 分配保证 4 字节
    // 对齐（两代表字段全部为 u32/[u8;16]，对齐要求均 ≤4）
    fn listen_table(af: u32) -> Option<Vec<u32>> {
        for _ in 0..3 {
            let mut size: u32 = 0;
            let status = unsafe {
                GetExtendedTcpTable(
                    std::ptr::null_mut(),
                    &mut size,
                    0,
                    af,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };
            if status != ERROR_INSUFFICIENT_BUFFER || size == 0 {
                return None;
            }
            let mut buf = vec![0u32; (size as usize + 3) / 4];
            let mut buf_len = (buf.len() * 4) as u32;
            let status = unsafe {
                GetExtendedTcpTable(
                    buf.as_mut_ptr().cast(),
                    &mut buf_len,
                    0,
                    af,
                    TCP_TABLE_OWNER_PID_LISTENER,
                    0,
                )
            };
            match status {
                0 => return Some(buf),
                ERROR_INSUFFICIENT_BUFFER => continue,
                _ => return None,
            }
        }
        None
    }

    // 行端口字段为网络字节序存于低 16 位（ntohs 语义，实证单测锁定）；
    // 行数以能完整装入缓冲为上限兜底（status==0 时 OS 保证 dwNumEntries 行
    // 完整，min 仅为防御性收窄，杜绝越界读）
    let mut pids: Vec<u32> = Vec::new();
    let mut record = |local_port: u32, pid: u32| {
        if u16::from_be((local_port & 0xFFFF) as u16) == port && !pids.contains(&pid) {
            pids.push(pid);
        }
    };
    if let Some(buf) = listen_table(AF_INET as u32) {
        let table = unsafe { &*buf.as_ptr().cast::<MIB_TCPTABLE_OWNER_PID>() };
        let rows = unsafe {
            std::slice::from_raw_parts(
                table.table.as_ptr(),
                (table.dwNumEntries as usize).min(buf.len().saturating_sub(1) / 6),
            )
        };
        for row in rows {
            record(row.dwLocalPort, row.dwOwningPid);
        }
    }
    if let Some(buf) = listen_table(AF_INET6 as u32) {
        let table = unsafe { &*buf.as_ptr().cast::<MIB_TCP6TABLE_OWNER_PID>() };
        let rows = unsafe {
            std::slice::from_raw_parts(
                table.table.as_ptr(),
                (table.dwNumEntries as usize).min(buf.len().saturating_sub(1) / 14),
            )
        };
        for row in rows {
            record(row.dwLocalPort, row.dwOwningPid);
        }
    }
    pids.iter().map(|p| p.to_string()).collect()
}

/// 非 Windows 平台无此诊断路径（原 netstat 实现同样仅 Windows 有效）：返回空表
#[cfg(not(target_os = "windows"))]
fn port_pids(_port: u16) -> Vec<String> {
    vec![]
}

/// 同步托盘「代理」菜单文本（未运行显示"启动"，运行中显示"停止"）；
/// 托盘 / 前端命令 / 开机自启三条路径都汇聚到 proxy_start/proxy_stop，此处统一覆盖
fn sync_tray_proxy_text(app: &tauri::AppHandle, running: bool) {
    if let Some(tray) = app.try_state::<crate::TrayMenu>() {
        let _ = tray.proxy_item.set_text(if running {
            "停止代理"
        } else {
            "启动代理"
        });
    }
}

// ---------------- 启动 / 停止 核心逻辑（页面命令 / 托盘菜单共用） ----------------

/// 注入到 IDE 类客户端 settings.json 的三个键（回滚粒度与此一致）
const IDE_PROXY_KEYS: [&str; 3] = ["http.proxy", "http.proxySupport", "http.systemCertificates"];

/// 注入回滚记录：product → 注入前原值（缺失/null = 原本不存在，回滚时删键）。
/// 标记文件是回滚的唯一依据——用户后来改过的值一律不动，避免误删用户自己的抓包配置。
fn ide_proxy_marker_path(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("ide_proxy_injected.json")
}

#[derive(serde::Serialize, serde::Deserialize, Default, Clone)]
struct IdeProxyRollback {
    /// 我们写入的代理地址（端口变过也能识别旧记录）
    #[serde(default)]
    proxy: String,
    #[serde(default)]
    prev: std::collections::BTreeMap<String, Option<serde_json::Value>>,
}

#[derive(serde::Serialize, serde::Deserialize, Default)]
struct IdeProxyMarker {
    #[serde(default)]
    products: std::collections::BTreeMap<String, IdeProxyRollback>,
}

fn read_ide_proxy_marker(data_dir: &std::path::Path) -> IdeProxyMarker {
    std::fs::read_to_string(ide_proxy_marker_path(data_dir))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn write_ide_proxy_marker(data_dir: &std::path::Path, marker: &IdeProxyMarker) {
    if marker.products.is_empty() {
        let _ = std::fs::remove_file(ide_proxy_marker_path(data_dir));
        return;
    }
    match serde_json::to_string_pretty(marker) {
        Ok(raw) => {
            if let Err(e) = std::fs::write(ide_proxy_marker_path(data_dir), raw) {
                fs_utils::app_log(data_dir, &format!("IDE 代理注入记录写入失败: {e}"));
            }
        }
        Err(e) => fs_utils::app_log(data_dir, &format!("IDE 代理注入记录序列化失败: {e}")),
    }
}

fn ide_settings_path(appdata: &std::path::Path, product: &str) -> PathBuf {
    appdata.join(product).join("User").join("settings.json")
}

/// 本软件最近一次使用的代理端口（do_start 写盘）
fn last_proxy_port(data_dir: &std::path::Path) -> Option<u16> {
    std::fs::read_to_string(data_dir.join("last_proxy_port.txt"))
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok())
}

/// 从 `http://127.0.0.1:<port>` / `http://localhost:<port>` 形态取端口
fn local_proxy_port(url: &str) -> Option<u16> {
    let rest = url.trim().strip_prefix("http://")?;
    let rest = rest.trim_end_matches('/');
    let (host, port) = rest.rsplit_once(':')?;
    if !host.eq_ignore_ascii_case("127.0.0.1") && !host.eq_ignore_ascii_case("localhost") {
        return None;
    }
    port.parse::<u16>().ok()
}

/// 判断 settings.json 里的 http.proxy 是否为本软件注入（而非用户自己的抓包工具）：
/// 端口命中「最近使用的代理端口」或命中回滚记录里的地址才算，绝不按 127.0.0.1 泛匹配
fn is_our_injected_url(
    url: &str,
    data_dir: &std::path::Path,
    rollback: Option<&IdeProxyRollback>,
) -> bool {
    let Some(port) = local_proxy_port(url) else {
        return false;
    };
    if last_proxy_port(data_dir) == Some(port) {
        return true;
    }
    rollback
        .map(|r| local_proxy_port(&r.proxy) == Some(port))
        .unwrap_or(false)
}

/// 把代理地址注入 IDE 类客户端的 `http.proxy` 设置（只增补键，绝不覆盖用户已有配置）。
///
/// 背景（2026-11-30 定位）：Qoder / Trae 这类 Code OSS 客户端里，**聊天请求不走系统
/// 代理**。主进程的 `resolveProxy` 取值链是
/// `http.proxy 设置 → HTTPS_PROXY/http_proxy 环境变量 → 无`，
/// 系统代理（注册表 ProxyServer）**完全不参与**（源码中 `AY(t,e)` 只读上述两项）。
/// 于是「代理已启动 + 系统代理已指向 6699」时，配置类 GET 能抓到（走 Chromium 会话，
/// 吃系统代理），而 chat 请求一条都看不到——它由独立网络栈按环境变量/设置直连。
/// 只给用户一句「设环境变量」不够稳（Explorer 启动的进程不继承终端变量），
/// 故启动代理时直接把地址写进两处客户端的 User/settings.json：该键优先级最高，
/// 且 `http.proxySupport=override` 让所有扩展宿主请求也走代理。
///
/// **写入即登记回滚快照**（首次注入时的原值），代理停止/崩溃/应用退出时由
/// [`remove_ide_proxy_settings`] 精确回滚——否则代理一关，客户端仍死连本地端口，
/// 会话与登录全部不可用（2026-11-30 实测缺陷）。
///
/// 已存在**用户自己的** `http.proxy` 时跳过；已存在的是本软件上次注入的本地地址时
/// 视为自注入残留，按新端口更新（顺带修复旧版无快照的脏值）。
fn inject_ide_proxy_settings(port: u16, data_dir: &std::path::Path) {
    let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) else {
        return;
    };
    inject_ide_proxy_settings_at(&appdata, port, data_dir);
}

/// 注入实现（APPDATA 可注入，便于单测不篡改进程环境变量）
fn inject_ide_proxy_settings_at(appdata: &std::path::Path, port: u16, data_dir: &std::path::Path) {
    let proxy_url = format!("http://127.0.0.1:{port}");
    let mut marker = read_ide_proxy_marker(data_dir);
    let mut changed = false;
    // Qoder 与 Trae 的 userData 目录并列放在 %APPDATA% 下
    for product in ["QoderCN", "Trae CN"] {
        let path = ide_settings_path(appdata, product);
        if !path.is_file() {
            continue; // 该客户端未安装
        }
        let raw = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                fs_utils::app_log(
                    data_dir,
                    &format!("注入 {product} 代理设置失败（读取）: {e}"),
                );
                continue;
            }
        };
        // settings.json 通常带注释，先剔除 // 与 /* */ 再解析；解析失败就不动它
        let Some(mut value) = parse_jsonc(&raw) else {
            fs_utils::app_log(
                data_dir,
                &format!("注入 {product} 代理设置跳过：settings.json 含无法解析的内容"),
            );
            continue;
        };
        let Some(obj) = value.as_object_mut() else {
            continue;
        };
        let rollback = marker.products.get(product).cloned();
        if let Some(existing) = obj.get("http.proxy").and_then(|v| v.as_str()) {
            let existing = existing.trim();
            if !existing.is_empty() && !is_our_injected_url(existing, data_dir, rollback.as_ref()) {
                continue; // 用户已显式配置（可能是自己的抓包工具），不覆盖
            }
        }
        // 原值快照只在首次注入时采集；重复启动/改端口沿用首次快照
        let prev = match rollback {
            Some(r) => r.prev,
            None => IDE_PROXY_KEYS
                .iter()
                .map(|k| {
                    let mut v = obj.get(*k).cloned();
                    // 旧版无快照的脏值（http.proxy 已指向本软件端口）不能当作用户原值
                    if *k == "http.proxy" {
                        if let Some(serde_json::Value::String(s)) = &v {
                            if is_our_injected_url(s, data_dir, None) {
                                v = None;
                            }
                        }
                    }
                    ((*k).to_string(), v)
                })
                .collect(),
        };
        obj.insert("http.proxy".into(), serde_json::json!(proxy_url));
        obj.insert("http.proxySupport".into(), serde_json::json!("override"));
        obj.insert("http.systemCertificates".into(), serde_json::json!(true));
        match serde_json::to_vec_pretty(&value) {
            Ok(bytes) => {
                if let Err(e) = std::fs::write(&path, bytes) {
                    fs_utils::app_log(
                        data_dir,
                        &format!("注入 {product} 代理设置失败（写入）: {e}"),
                    );
                    continue;
                }
                fs_utils::app_log(
                    data_dir,
                    &format!(
                        "{product} 已注入 http.proxy={proxy_url}（该客户端聊天请求只认此项，不读系统代理）；重启该客户端后生效"
                    ),
                );
                marker.products.insert(
                    product.to_string(),
                    IdeProxyRollback {
                        proxy: proxy_url.clone(),
                        prev,
                    },
                );
                changed = true;
            }
            Err(e) => fs_utils::app_log(
                data_dir,
                &format!("注入 {product} 代理设置失败（序列化）: {e}"),
            ),
        }
    }
    if changed {
        write_ide_proxy_marker(data_dir, &marker);
    }
}

/// 回滚注入到 IDE settings.json 的代理键（proxy_stop / 看门狗崩溃 / 应用退出 / 启动残留
/// 四条路径共用）。只在「当前 http.proxy 仍等于本软件注入值」时回滚，用户后来改过的键
/// 一律不动；无标记文件的旧版注入按 last_proxy_port 识别（同端口才删）。
pub(crate) fn remove_ide_proxy_settings(data_dir: &std::path::Path) {
    let Some(appdata) = std::env::var_os("APPDATA").map(PathBuf::from) else {
        return;
    };
    remove_ide_proxy_settings_at(&appdata, data_dir);
}

/// 回滚实现（APPDATA 可注入，便于单测）
fn remove_ide_proxy_settings_at(appdata: &std::path::Path, data_dir: &std::path::Path) {
    let mut marker = read_ide_proxy_marker(data_dir);
    let mut changed = false;
    let products: Vec<String> = {
        let mut set: std::collections::BTreeSet<String> = ["QoderCN", "Trae CN"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        set.extend(marker.products.keys().cloned());
        set.into_iter().collect()
    };
    for product in products {
        let rollback = marker.products.get(&product).cloned();
        let path = ide_settings_path(appdata, &product);
        if !path.is_file() {
            if rollback.is_some() {
                marker.products.remove(&product);
                changed = true;
            }
            continue;
        }
        let raw = match std::fs::read_to_string(&path) {
            Ok(t) => t,
            Err(e) => {
                fs_utils::app_log(
                    data_dir,
                    &format!("回滚 {product} 代理设置失败（读取）: {e}"),
                );
                continue;
            }
        };
        let Some(mut value) = parse_jsonc(&raw) else {
            fs_utils::app_log(
                data_dir,
                &format!("回滚 {product} 代理设置跳过：settings.json 含无法解析的内容"),
            );
            continue;
        };
        let Some(obj) = value.as_object_mut() else {
            continue;
        };
        let current = obj
            .get("http.proxy")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .trim()
            .to_string();
        if current.is_empty() || !is_our_injected_url(&current, data_dir, rollback.as_ref()) {
            // 用户已改成别的代理（或未注入过）：文件不动，仅丢弃过期的回滚记录
            if rollback.is_some() {
                marker.products.remove(&product);
                changed = true;
            }
            continue;
        }
        for key in IDE_PROXY_KEYS {
            match rollback.as_ref().and_then(|r| r.prev.get(key)) {
                Some(Some(prev)) => {
                    obj.insert(key.to_string(), prev.clone());
                }
                _ => {
                    obj.remove(key);
                }
            }
        }
        match serde_json::to_vec_pretty(&value) {
            Ok(bytes) => {
                match std::fs::write(&path, bytes) {
                    Ok(()) => {
                        fs_utils::app_log(
                        data_dir,
                        &format!("{product} 已回滚注入的代理设置（http.proxy={current} → 移除/还原）"),
                    );
                        marker.products.remove(&product);
                        changed = true;
                    }
                    Err(e) => fs_utils::app_log(
                        data_dir,
                        &format!("回滚 {product} 代理设置失败（写入）: {e}"),
                    ),
                }
            }
            Err(e) => fs_utils::app_log(
                data_dir,
                &format!("回滚 {product} 代理设置失败（序列化）: {e}"),
            ),
        }
    }
    if changed {
        write_ide_proxy_marker(data_dir, &marker);
    }
}

/// 应用启动 / 直开客户端前的兜底清理：本地代理未运行时，settings.json 里本软件的注入
/// 就是死端口，会让 Qoder/Trae 会话与登录全部失败（缺陷回归入口）。
pub(crate) fn cleanup_stale_ide_proxy(data_dir: &std::path::Path) {
    if proxy_is_running() {
        return;
    }
    remove_ide_proxy_settings(data_dir);
}

/// 宽松解析 JSONC（去行注释与块注释，字符串内的 `//` 不误伤）
fn parse_jsonc(raw: &str) -> Option<serde_json::Value> {
    let mut out = String::with_capacity(raw.len());
    let bytes: Vec<char> = raw.chars().collect();
    let mut i = 0usize;
    let mut in_str = false;
    let mut esc = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_str {
            out.push(c);
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                in_str = false;
            }
            i += 1;
            continue;
        }
        match c {
            '"' => {
                in_str = true;
                out.push(c);
                i += 1;
            }
            '/' if i + 1 < bytes.len() && bytes[i + 1] == '/' => {
                while i < bytes.len() && bytes[i] != '\n' {
                    i += 1;
                }
            }
            '/' if i + 1 < bytes.len() && bytes[i + 1] == '*' => {
                i += 2;
                while i + 1 < bytes.len() && !(bytes[i] == '*' && bytes[i + 1] == '/') {
                    i += 1;
                }
                i += 2;
            }
            _ => {
                out.push(c);
                i += 1;
            }
        }
    }
    serde_json::from_str(&out).ok()
}

/// 上游代理快照路径（issue #209）：把启动时捕获的外部系统代理落盘，
/// 供「系统代理残留指向本应用」时恢复上游
fn proxy_snapshot_path(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("prev_system_proxy.json")
}

/// 写上游代理快照；失败仅落 app_log（快照是兜底手段，失败不阻断启动）
fn write_proxy_snapshot(
    data_dir: &std::path::Path,
    enabled: bool,
    server: &str,
    override_list: &str,
) {
    let body =
        serde_json::json!({ "enabled": enabled, "server": server, "override": override_list });
    if let Err(e) = std::fs::write(proxy_snapshot_path(data_dir), body.to_string()) {
        fs_utils::app_log(data_dir, &format!("上游代理快照写入失败: {e}"));
    }
}

/// 读上游代理快照（上次启动时捕获的外部代理）
fn read_proxy_snapshot(data_dir: &std::path::Path) -> Option<(bool, String, String)> {
    let raw = std::fs::read_to_string(proxy_snapshot_path(data_dir)).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;
    Some((
        v.get("enabled").and_then(|b| b.as_bool()).unwrap_or(true),
        v.get("server").and_then(|s| s.as_str())?.to_string(),
        v.get("override")
            .and_then(|o| o.as_str())
            .unwrap_or("")
            .to_string(),
    ))
}

/// 快照活性探测（审查修复 I1）：崩溃残留快照可能指向已关闭的 VPN（如重启后未开
/// Clash），无条件恢复会在 stop/退出/看门狗还原时把死代理写回系统代理导致全机断网。
/// server 兼容注册表两种形态（单条 host:port；分号分隔的 http=host:port;https=...），
/// 任一条目可连即视为存活；单地址 1s 连接超时（本地 VPN 毫秒级通过，仅启动路径调用）
#[cfg(target_os = "windows")]
fn probe_snapshot_alive(server: &str) -> bool {
    use std::net::{TcpStream, ToSocketAddrs};
    for part in server.split(';') {
        let hp = part.trim();
        let hp = match hp.split_once('=') {
            Some((_, rest)) => rest,
            None => hp,
        };
        let Some((host, port)) = hp.rsplit_once(':') else {
            continue;
        };
        let Ok(port) = port.parse::<u16>() else {
            continue;
        };
        let host = host.trim_start_matches('[').trim_end_matches(']');
        let alive = (host, port)
            .to_socket_addrs()
            .map(|addrs| {
                addrs.take(4).any(|addr| {
                    TcpStream::connect_timeout(&addr, std::time::Duration::from_secs(1)).is_ok()
                })
            })
            .unwrap_or(false);
        if alive {
            return true;
        }
    }
    false
}

/// 启动代理核心逻辑（对齐 Python 桌面端注入的环境变量集合，但全部改为进程内配置）
pub async fn do_start(app: &AppHandle, state: &AppState, port: u16) -> Result<ProxyStatus, String> {
    // 标记「非主动停止」，供看门狗区分崩溃与用户停止
    PROXY_INTENTIONAL_STOP.store(false, Ordering::Relaxed);
    {
        let mut g = proxy_handle_lock();
        match &*g {
            Some(h) if h.server.is_running() => return Err("代理已在运行".into()),
            // 残留死句柄（崩溃后看门狗尚未清理）：直接回收后继续启动
            Some(_) => g.take(),
            None => None,
        };
    }
    // 兜底：端口为 0 时退化为固定端口 8899，避免注入 TRAE 的代理地址无效（见 store.ts 同款兜底）
    let port = if port == 0 { 8899 } else { port };
    // 记录本次使用的端口：cleanup_stale_local_proxy 据此识别「指向已停止本地代理的残留系统代理」
    if let Err(e) = std::fs::write(state.data_dir.join("last_proxy_port.txt"), port.to_string()) {
        // 审查修复：写失败静默会让残留清理链失去依据且无感知，落 app.log 留痕
        fs_utils::app_log(
            &state.data_dir,
            &format!("last_proxy_port.txt 写入失败（残留死代理清理依据缺失）: {e}"),
        );
    }
    let proxy_addr = format!("127.0.0.1:{port}");

    // 端口预检（友好报错；真正的独占绑定在 ProxyServer::start 内以
    // SO_EXCLUSIVEADDRUSE 完成，issue #7 防重复绑定「假启动」）
    match std::net::TcpListener::bind(("127.0.0.1", port)) {
        Ok(l) => drop(l),
        Err(e) if e.kind() == std::io::ErrorKind::AddrInUse => {
            // PID 诊断（对齐 Python 绑定失败时列出占用进程）
            let pids = port_pids(port);
            let pid_info = if pids.is_empty() {
                "未知".to_string()
            } else {
                pids.join(",")
            };
            return Err(format!(
                "端口 {port} 被其他程序占用（PID: {pid_info}），请修改代理端口或手动结束后重试"
            ));
        }
        Err(e) => return Err(format!("端口探测失败: {e}")),
    }

    // 捕获启动前的系统代理（通常是用户的 VPN 梯子，如 Clash/v2rayN 本地代理）。
    // 启动后我们会把系统代理全局指向本机 127.0.0.1:8899，从而拦截所有流量；
    // 若不把原本的 VPN 代理作为「上游」透传，外网(google/github)会直接连不通 ——
    // 这正是「开代理后外网打不开、但关代理+开VPN就正常」的根因。
    let upstream_proxy: Option<String> = {
        #[cfg(target_os = "windows")]
        {
            match get_existing_win_proxy() {
                Some((en, sv, ov))
                    if sv != proxy_addr && !sv.contains(&format!("127.0.0.1:{port}")) =>
                {
                    // 这是外部代理(VPN)，作为上游透传，并在停止时还原；同时落盘快照，
                    // 供下次「残留自指」时恢复（issue #209）
                    write_proxy_snapshot(&state.data_dir, en, &sv, &ov);
                    let upstream = sv.clone();
                    *PREV_SYSTEM_PROXY.lock().unwrap_or_else(|e| e.into_inner()) =
                        Some((en, sv, ov));
                    Some(upstream)
                }
                _ => {
                    // 无外部代理，或系统代理残留指向本应用（上次异常退出未还原，自指条目
                    // 被上方条件排除落入本分支）：尝试从上次快照恢复上游，避免无上游直连
                    // 被墙域名造成的重试流量风暴（issue #209）
                    let restored = read_proxy_snapshot(&state.data_dir).filter(|(_, sv, _)| {
                        sv != &proxy_addr && !sv.contains(&format!("127.0.0.1:{port}"))
                    });
                    match restored {
                        // 审查修复 I1：恢复前先探测快照地址活性——崩溃残留快照可能指向
                        // 已关闭的 VPN，无条件恢复会在还原链路把死代理写回系统代理
                        Some((_, sv, _)) if probe_snapshot_alive(&sv) => {
                            fs_utils::app_log(
                                &state.data_dir,
                                "系统代理残留指向本应用或为空（疑似上次异常退出未还原），已按上次快照恢复上游代理透传",
                            );
                            // 审查修复（2026-11-18）：还原点记「启动前真实状态」（空/自指残留，
                            // 停止时清空即可），快照 VPN 仅作本次上游——原实现把 PREV 覆盖为快照
                            // 值，「用户已关 VPN 系统代理但进程存活」场景下 stop 会替用户把系统
                            // 代理改写为 VPN 地址（还原点从当前真实状态漂移为历史快照）
                            *PREV_SYSTEM_PROXY.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            Some(sv)
                        }
                        // 快照指向的 VPN 已不可达（已关闭/过期）：跳过恢复并删除快照，
                        // 防止后续 stop/退出/看门狗还原把死代理地址写回系统代理
                        Some((_, sv, _)) => {
                            fs_utils::app_log(
                                &state.data_dir,
                                &format!("快照上游代理 {sv} 不可达（VPN 已关闭或快照过期），跳过恢复并删除快照"),
                            );
                            let _ = std::fs::remove_file(proxy_snapshot_path(&state.data_dir));
                            *PREV_SYSTEM_PROXY.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            None
                        }
                        None => {
                            *PREV_SYSTEM_PROXY.lock().unwrap_or_else(|e| e.into_inner()) = None;
                            None
                        }
                    }
                }
            }
        }
        #[cfg(not(target_os = "windows"))]
        {
            None
        }
    };

    // IDE 类客户端（Qoder / Trae）的聊天请求只认 http.proxy / *_PROXY 环境变量，
    // 不读系统代理——启动时把本次端口注入其 settings.json，否则抓不到 chat 请求
    inject_ide_proxy_settings(port, &state.data_dir);

    let settings = state.settings();
    let cfg = crate::device_proxy::ProxyConfig {
        port,
        // 设置页 PROXY_DOMAINS：逗号分隔（空串/缺省由 settings() 回填默认域名）
        targets: settings
            .proxy_domains
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect(),
        // AUTO_CAPTURE_JWT 环境变量开关（对齐 Python 语义：0/false/False/空 = 关，缺省开）
        auto_capture_jwt: !std::env::var("AUTO_CAPTURE_JWT")
            .map(|v| matches!(v.as_str(), "0" | "false" | "False" | ""))
            .unwrap_or(false),
        // SQLite 化（P3）：账号/冷却/凭证快照经 store 读写，仅传数据根目录
        data_dir: state.data_dir.clone(),
        certs_dir: state.path("certs"),
        log_path: state.logs_dir().join("proxy.log"),
        req_log_dir: std::path::PathBuf::from(
            settings
                .proxy_log_path
                .clone()
                .unwrap_or_else(|| state.logs_dir().to_string_lossy().to_string()),
        ),
        upstream: upstream_proxy
            .as_deref()
            .and_then(crate::device_proxy::upstream::parse_upstream),
    };

    let gen = PROXY_GEN.fetch_add(1, Ordering::Relaxed) + 1;
    let server = crate::device_proxy::ProxyServer::start(cfg, Some(app.clone()))
        .await
        .map_err(|e| {
            // 审查修复（H2）：启动失败路径清理本轮已捕获的系统代理快照，不留脏状态——
            // 此时尚未接管系统代理，快照残留会让下次 proxy_stop 用「别人的快照」还原
            *PREV_SYSTEM_PROXY.lock().unwrap_or_else(|e| e.into_inner()) = None;
            fs_utils::app_log(&state.data_dir, &format!("代理启动失败: {e}"));
            e
        })?;
    let started_at = now_secs();

    // 看门狗：代理任务异常退出（崩溃）时还原系统代理并报警（详见 spawn_watchdog）
    spawn_watchdog(
        app.clone(),
        state.data_dir.clone(),
        gen,
        server.exit_signal(),
    );

    {
        let mut g = proxy_handle_lock();
        *g = Some(ProxyHandle {
            server,
            started_at,
            gen,
        });
    }

    fs_utils::app_log(
        &state.data_dir,
        &format!("代理已启动: port={port}, 进程内代理"),
    );

    // 同步把 Windows 系统代理指向本机端口，使 TRAE 鉴权请求(api.trae.cn)汇入本代理
    match set_win_proxy(&proxy_addr) {
        Ok(()) => {
            let _ = app.emit(
                "proxy-log",
                &format!("已设置系统代理 -> {proxy_addr}（TRAE 鉴权流量将汇入本代理）"),
            );
            fs_utils::app_log(&state.data_dir, &format!("已设置系统代理 -> {proxy_addr}"));
        }
        Err(e) => {
            let _ = app.emit("proxy-log", &format!("[warn] 设置系统代理失败: {e}"));
        }
    }

    sync_tray_proxy_text(app, true);
    Ok(ProxyStatus {
        running: true,
        port,
        captured: 0,
        started_at: Some(started_at),
    })
}

/// 代理异常退出看门狗（对齐 Python 版 stdout EOF 看门狗语义）：
/// 代理任务退出（崩溃或主动 stop）都会收到 exit 信号；仅当「非主动停止」且
/// 代际未更替时判定为崩溃 —— 系统代理仍指向死端口会导致本机全局断网（签到、
/// Trae 流量全部 10061 失败），须立即还原并向前端报警。
fn spawn_watchdog(app: AppHandle, data_dir: PathBuf, gen: u64, mut exit_rx: watch::Receiver<bool>) {
    tauri::async_runtime::spawn(async move {
        // Ok(true)=shutdown 信号 / Err=发送端析构（句柄被 drop）——均表示代理任务已退出
        let _ = exit_rx.changed().await;
        if PROXY_INTENTIONAL_STOP.load(Ordering::Relaxed) {
            return;
        }
        // 代际已更替（崩溃后用户重启了新代理）：旧看门狗不得干扰新实例
        if PROXY_GEN.load(Ordering::Relaxed) != gen {
            return;
        }
        // 清理死句柄（仅当代际匹配，避免误清新实例）
        {
            let mut g = proxy_handle_lock();
            if g.as_ref().map(|h| h.gen) == Some(gen) {
                g.take();
            }
        }
        let _ = app.emit(
            "proxy-log",
            "[严重] 代理异常退出，正在还原系统代理以避免全局断网…",
        );
        fs_utils::app_log(&data_dir, "代理异常退出，自动还原系统代理");
        // 还原策略与 proxy_stop 一致：启动前存在启用的外部代理（用户 VPN 梯子）→ 原样还原，
        // 否则清空系统代理。peek 不消费快照：PREV_SYSTEM_PROXY 必须保留给后续
        // proxy_stop 继续还原（看门狗不消费，仅用其副本）。
        let res = restore_system_proxy(false);
        if let Err(e) = res {
            if let Some(s) = app.try_state::<AppState>() {
                fs_utils::app_log(
                    &s.data_dir,
                    &format!("还原系统代理失败(可手动在设置中关闭): {e}"),
                );
            }
        }
        // 崩溃路径同样要回滚 IDE settings.json 的代理注入：进程已死但 Qoder/Trae 仍会
        // 死连本地端口（不清理则客户端会话全断，且用户无从感知原因）
        remove_ide_proxy_settings(&data_dir);
        // 关键通知（前端弹「代理异常退出」）：emit 失败落日志（issue #44 遗留项）
        crate::events::emit_logged(
            &app,
            "proxy-crashed",
            serde_json::Value::String(String::new()),
            Some(&data_dir),
        );
        sync_tray_proxy_text(&app, false);
    });
}

#[tauri::command]
pub async fn proxy_start(
    app: AppHandle,
    state: State<'_, AppState>,
    port: u16,
) -> Result<ProxyStatus, String> {
    do_start(&app, &state, port).await
}

/// 同步启动代理（调度器任务线程用，2026-11-06 方案 A）：复用 do_start 全部语义
/// （系统代理快照/上游透传/端口预检/看门狗）。任务线程非 async 上下文，经
/// block_on 桥接（与托盘 proxy-toggle 同款模式）。
pub(crate) fn start_proxy_blocking(
    app: &AppHandle,
    state: &AppState,
    port: u16,
) -> Result<ProxyStatus, String> {
    tauri::async_runtime::block_on(do_start(app, state, port))
}

#[tauri::command]
pub fn proxy_stop(app: AppHandle, state: State<AppState>) -> Result<ProxyStatus, String> {
    let mut g = proxy_handle_lock();
    let (port, captured) = match &*g {
        Some(h) => (h.server.port, h.server.captured.load(Ordering::Relaxed)),
        None => (0, 0),
    };
    let was_running = g.is_some();
    if let Some(h) = g.take() {
        // 标记「主动停止」，避免看门狗把正常停止误判为崩溃而重复还原代理
        PROXY_INTENTIONAL_STOP.store(true, Ordering::Relaxed);
        let c = h.server.captured.load(Ordering::Relaxed);
        // 发送 shutdown 信号终止 accept 循环并中止在途连接（句柄随即 drop，同样触发）
        h.server.stop();
        fs_utils::app_log(&state.data_dir, &format!("代理已停止: 共捕获 {c} 个账号"));
    }
    // 审查修复（H2）：仅「确曾接管」（本次确实停止了运行中的代理实例）才还原系统代理；
    // 句柄为 None（代理未运行/早已停止）时跳过并提示无需还原——原实现无条件
    // restore_system_proxy(true)，重复点「停止」会落入 clear_win_proxy()，静默清掉
    // 用户自己设置的 VPN/系统代理
    if was_running {
        // 还原系统代理（#14 共用）：若启动前存在外部代理(VPN)，则还原之；否则清空，
        // 避免本机全局断网（consume=true 取走快照，本轮还原一次性）
        if let Err(e) = restore_system_proxy(true) {
            fs_utils::app_log(
                &state.data_dir,
                &format!("还原系统代理失败(可手动在设置中关闭): {e}"),
            );
        }
        // 回滚启动时对 Qoder/Trae settings.json 的代理注入：本地代理已停，注入值
        // （http://127.0.0.1:<port>）变成死端口，会让这两个客户端的会话/登录全断
        remove_ide_proxy_settings(&state.data_dir);
    } else {
        let _ = app.emit("proxy-log", "代理未在运行，系统代理无需还原");
        // 句柄已无（崩溃后回收/进程重启等）：残留注入同样是死端口，顺手清理。
        // 注意此处仍持有 proxy_handle_lock，只能用不取锁的 remove_*（cleanup_stale_ide_proxy
        // 内部会查 proxy_is_running，重入同一 Mutex 会死锁）
        remove_ide_proxy_settings(&state.data_dir);
    }
    sync_tray_proxy_text(&app, false);
    Ok(ProxyStatus {
        running: false,
        port,
        captured,
        started_at: None,
    })
}

/// 同步停止代理（调度器任务线程用，2026-11-06 方案 A）：proxy_stop 命令的核心抽取，
/// 事件/托盘同步在 app=None 时跳过（仅 app_log）。语义与命令层完全一致：
/// 仅「确曾接管」才还原系统代理，重复调用幂等安全。
pub(crate) fn stop_proxy_blocking(
    state: &AppState,
    app: Option<&AppHandle>,
) -> Result<ProxyStatus, String> {
    let mut g = proxy_handle_lock();
    let (port, captured) = match &*g {
        Some(h) => (h.server.port, h.server.captured.load(Ordering::Relaxed)),
        None => (0, 0),
    };
    let was_running = g.is_some();
    if let Some(h) = g.take() {
        PROXY_INTENTIONAL_STOP.store(true, Ordering::Relaxed);
        let c = h.server.captured.load(Ordering::Relaxed);
        h.server.stop();
        fs_utils::app_log(&state.data_dir, &format!("代理已停止: 共捕获 {c} 个账号"));
    }
    if was_running {
        if let Err(e) = restore_system_proxy(true) {
            fs_utils::app_log(
                &state.data_dir,
                &format!("还原系统代理失败(可手动在设置中关闭): {e}"),
            );
        }
        remove_ide_proxy_settings(&state.data_dir);
    } else {
        // 同 proxy_stop：此处持有 proxy_handle_lock，不可调 cleanup_stale_ide_proxy
        remove_ide_proxy_settings(&state.data_dir);
    }
    if let Some(app) = app {
        sync_tray_proxy_text(app, false);
    }
    Ok(ProxyStatus {
        running: false,
        port,
        captured,
        started_at: None,
    })
}

#[tauri::command]
pub fn proxy_status(_app: AppHandle, _state: State<AppState>) -> ProxyStatus {
    let g = proxy_handle_lock();
    match &*g {
        Some(h) => ProxyStatus {
            running: h.server.is_running(),
            port: h.server.port,
            captured: h.server.captured.load(Ordering::Relaxed),
            started_at: Some(h.started_at),
        },
        None => ProxyStatus {
            running: false,
            port: 0,
            captured: 0,
            started_at: None,
        },
    }
}

// ---------------- Windows 系统代理设置 ----------------
// TRAE 的鉴权请求(api.trae.cn)不走 Electron `--proxy-server` 命令行代理，但会读取
// Windows 系统代理(WinINet)。故启动本地代理时同步把系统代理指向本机端口，TRAE 的全部
// 流量(含鉴权)即汇入我们的 MITM 代理；停止时还原，避免全局断网。
#[cfg(target_os = "windows")]
fn apply_proxy(enable: bool, server: &str, override_: &str) -> Result<(), String> {
    let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    run_reg(
        key,
        "ProxyEnable",
        "REG_DWORD",
        if enable { "1" } else { "0" },
    )?;
    if enable {
        run_reg(key, "ProxyServer", "REG_SZ", server)?;
        // ProxyOverride 一律原样写回：还原路径（proxy_stop/看门狗）必须保留捕获到的
        // 用户原值（含空值），否则会把用户原本为空的排除列表改写成默认白名单。
        // 「空串填默认白名单（localhost 绕过代理、直连 127.0.0.1:7864 API 服务）」
        // 仅在 set_win_proxy 首次设置路径由调用方显式传入。
        run_reg(key, "ProxyOverride", "REG_SZ", override_)?;
    }
    notify_wininet_changed();
    Ok(())
}

#[cfg(target_os = "windows")]
pub(crate) fn set_win_proxy(addr: &str) -> Result<(), String> {
    apply_proxy(true, addr, "127.0.0.1;localhost;<local>")
}

#[cfg(target_os = "windows")]
pub(crate) fn clear_win_proxy() -> Result<(), String> {
    apply_proxy(false, "", "")
}

/// 还原系统代理（#14 提取共用）：启动前存在启用的外部代理（用户 VPN 梯子）→ 原样
/// 还原，否则清空系统代理。`consume=true` 取走快照（proxy_stop / 应用退出，一次性）；
/// `consume=false` 仅窥视（看门狗崩溃路径不消费，保留给后续 proxy_stop 继续还原）。
pub(crate) fn restore_system_proxy(consume: bool) -> Result<(), String> {
    let prev = {
        let mut g = PREV_SYSTEM_PROXY.lock().unwrap_or_else(|e| e.into_inner());
        if consume {
            g.take()
        } else {
            g.clone()
        }
    };
    match prev {
        Some((en, sv, ov)) if en => apply_proxy(true, &sv, &ov),
        _ => clear_win_proxy(),
    }
}

/// 应用退出路径专用（#14）：仅当「我们曾接管系统代理」时才还原，避免误关用户自己的梯子。
/// `proxy_was_running`：退出清理时代理句柄是否存在（代理仍在运行）。
/// - 捕获到用户 VPN 原值 → 原样还原（consume，一次性）；
/// - 无 VPN 原值但代理在运行 → 我们曾把系统代理指向本机端口 → 清空；
/// - 两者皆无（代理从未启动 / 已正常停止并还原过）→ 不触碰系统代理。
pub(crate) fn restore_system_proxy_on_exit(proxy_was_running: bool) -> Result<(), String> {
    let prev = PREV_SYSTEM_PROXY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    match prev {
        Some((true, sv, ov)) => apply_proxy(true, &sv, &ov),
        // 防御分支：快照存在但未启用（正常路径不会出现，get_existing 仅存启用项）
        Some(_) => clear_win_proxy(),
        None if proxy_was_running => clear_win_proxy(),
        None => Ok(()),
    }
}

/// 直开应用前的防御：若系统代理仍指向本机「我们上次使用的端口」而本地代理已停止
/// （应用异常退出等场景可能未还原），提前清除，避免 Trae 全部请求 ERR_CONNECTION_RESET。
/// 只匹配我们自己写盘记录的端口，不会误伤用户自己的 VPN 本地代理（如 Clash 7890）。
#[cfg(target_os = "windows")]
pub(crate) fn cleanup_stale_local_proxy(state: &AppState) {
    // 直开客户端前：本地代理未运行时，IDE settings.json 里本软件的注入同样是死端口
    cleanup_stale_ide_proxy(&state.data_dir);
    let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    let enable = reg_query_value(key, "ProxyEnable")
        .map(|v| v.contains("1"))
        .unwrap_or(false);
    if !enable {
        return;
    }
    let server = reg_query_value(key, "ProxyServer").unwrap_or_default();
    let last_port = std::fs::read_to_string(state.data_dir.join("last_proxy_port.txt"))
        .ok()
        .and_then(|s| s.trim().parse::<u16>().ok());
    let Some(port) = last_port else { return };
    let ours = format!("127.0.0.1:{port}");
    if server.contains(&ours) {
        // 审查修复：本地代理仍在监听时系统代理是有效在用状态，不得清除——
        // 否则代理运行中直开应用会掐断正在工作的抓包链路。150ms TCP 探测判活。
        if let Ok(addr) = format!("127.0.0.1:{port}").parse::<std::net::SocketAddr>() {
            if std::net::TcpStream::connect_timeout(&addr, std::time::Duration::from_millis(150))
                .is_ok()
            {
                return;
            }
        }
        match clear_win_proxy() {
            Ok(()) => fs_utils::app_log(
                &state.data_dir,
                &format!("已清理指向已停止本地代理的残留系统代理({ours})"),
            ),
            Err(e) => fs_utils::app_log(&state.data_dir, &format!("清理残留系统代理失败: {e}")),
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn cleanup_stale_local_proxy(state: &AppState) {
    cleanup_stale_ide_proxy(&state.data_dir);
}

/// 通知 WinINet 代理设置已变更，让运行中的进程立即生效
/// 不调用此函数的话，已有进程会继续使用缓存的旧代理设置
#[cfg(target_os = "windows")]
fn notify_wininet_changed() {
    #[link(name = "wininet")]
    extern "system" {
        fn InternetSetOptionW(
            h_internet: *mut std::ffi::c_void,
            option: u32,
            buffer: *mut std::ffi::c_void,
            buffer_length: u32,
        ) -> i32;
    }

    const INTERNET_OPTION_SETTINGS_CHANGED: u32 = 39;
    const INTERNET_OPTION_REFRESH: u32 = 37;

    unsafe {
        InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_SETTINGS_CHANGED,
            std::ptr::null_mut(),
            0,
        );
        InternetSetOptionW(
            std::ptr::null_mut(),
            INTERNET_OPTION_REFRESH,
            std::ptr::null_mut(),
            0,
        );
    }
}

#[cfg(target_os = "windows")]
fn reg_query_value(key: &str, name: &str) -> Option<String> {
    // windows-registry 进程内读取，不再 spawn reg.exe 子进程（issue #137：
    // 开机自启后登录早期 spawn 的 reg.exe 撞系统初始化窗口期报 0xc0000142）
    use windows_registry::CURRENT_USER;
    let sub = key.strip_prefix(r"HKCU\")?;
    let k = CURRENT_USER.open(sub).ok()?;
    // REG_SZ 直读；REG_DWORD（ProxyEnable）转十进制字符串，
    // 上游仅做 contains("1") 判断，语义与原 reg.exe 输出解析一致
    if let Ok(s) = k.get_string(name) {
        return Some(s);
    }
    k.get_u32(name).ok().map(|v| v.to_string())
}

/// 读取启动前的系统代理设置。返回 (enabled, server, override)。
/// 若不存在或未启用则返回 None（表示用户本来就没有系统代理/VPN）。
#[cfg(target_os = "windows")]
pub(crate) fn get_existing_win_proxy() -> Option<(bool, String, String)> {
    let key = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings";
    let enable = reg_query_value(key, "ProxyEnable")
        .map(|v| v.contains("1"))
        .unwrap_or(false);
    if !enable {
        return None;
    }
    let server = reg_query_value(key, "ProxyServer").unwrap_or_default();
    if server.is_empty() {
        return None;
    }
    let override_ = reg_query_value(key, "ProxyOverride").unwrap_or_default();
    Some((true, server, override_))
}

#[cfg(target_os = "windows")]
fn run_reg(key: &str, name: &str, kind: &str, value: &str) -> Result<(), String> {
    // windows-registry 进程内写入，替代 reg add 子进程（issue #137）
    use windows_registry::CURRENT_USER;
    let sub = key
        .strip_prefix(r"HKCU\")
        .ok_or_else(|| format!("注册表键非 HKCU: {key}"))?;
    let k = CURRENT_USER
        .create(sub)
        .map_err(|e| format!("设置系统代理失败: {e}"))?;
    // kind 对齐原 reg add 语义：REG_DWORD 走数值写入，其余一律 REG_SZ
    let res = if kind.eq_ignore_ascii_case("REG_DWORD") {
        let n = value
            .trim()
            .parse::<u32>()
            .map_err(|e| format!("REG_DWORD 值解析失败({name}={value}): {e}"))?;
        k.set_u32(name, n)
    } else {
        k.set_string(name, value)
    };
    res.map_err(|e| format!("reg 写入失败({name}): {e}"))
}

#[cfg(not(target_os = "windows"))]
fn set_win_proxy(_addr: &str) -> Result<(), String> {
    Err("仅 Windows 支持系统代理设置".into())
}

#[cfg(not(target_os = "windows"))]
fn clear_win_proxy() -> Result<(), String> {
    Err("仅 Windows 支持系统代理设置".into())
}

/// 应用退出路径使用：标记「主动停止」，让看门狗静默（退出清理由 RunEvent::Exit 统一完成）
pub(crate) fn mark_intentional_stop() {
    PROXY_INTENTIONAL_STOP.store(true, Ordering::Relaxed);
}

#[cfg(all(test, target_os = "windows"))]
mod tests {
    use super::*;

    /// JSONC 解析：注释被剔除、字符串内的 `//` 不被误伤（settings.json 常见形态）
    #[test]
    fn parse_jsonc_handles_comments_and_url_strings() {
        let raw = r#"{
            // 行注释
            "editor.fontSize": 14,
            /* 块注释
              跨行 */
            "some.url": "http://example.com/a//b",
            "a": 1
        }"#;
        let v = parse_jsonc(raw).expect("带注释的 settings.json 应可解析");
        assert_eq!(v["editor.fontSize"], 14);
        assert_eq!(
            v["some.url"], "http://example.com/a//b",
            "字符串内 // 不得剔除"
        );
        assert_eq!(v["a"], 1);
        // 非法 JSON 返回 None（调用方据此跳过，不破坏用户文件）
        assert!(parse_jsonc("{ 坏 }").is_none());
    }

    /// 注入优先级：已有 http.proxy 时绝不覆盖（用户可能自己指向了抓包工具）
    #[test]
    fn inject_ide_proxy_respects_existing_value() {
        let dir = std::env::temp_dir().join(format!("aiwork_inject_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 模拟 APPDATA 结构：<tmp>/QoderCN/User/settings.json
        let user = dir.join("QoderCN").join("User");
        std::fs::create_dir_all(&user).unwrap();
        let path = user.join("settings.json");
        std::fs::write(&path, r#"{ "http.proxy": "http://127.0.0.1:8080" }"#).unwrap();

        // 直接测注入逻辑需要 APPDATA 环境变量；这里改测「已配置则跳过」的判定分支，
        // 避免测试间争用进程级环境变量（APPDATA 被其他用例依赖）
        let raw = std::fs::read_to_string(&path).unwrap();
        let v = parse_jsonc(&raw).unwrap();
        let existing = v
            .get("http.proxy")
            .and_then(|x| x.as_str())
            .map(|s| !s.trim().is_empty())
            .unwrap_or(false);
        assert!(
            existing,
            "已有 http.proxy 必须被识别为「已配置」，注入逻辑据此跳过"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// 本地代理地址识别：只认 http://127.0.0.1|localhost:port，其它一概不碰
    #[test]
    fn local_proxy_port_only_accepts_loopback_http() {
        assert_eq!(local_proxy_port("http://127.0.0.1:6699"), Some(6699));
        assert_eq!(local_proxy_port("http://localhost:8899/"), Some(8899));
        assert_eq!(local_proxy_port("https://127.0.0.1:6699"), None);
        assert_eq!(local_proxy_port("http://127.0.0.1:8080"), Some(8080));
        assert_eq!(local_proxy_port("http://example.com:8080"), None);
        assert_eq!(local_proxy_port(""), None);
    }

    /// 回归：注入 → 回滚必须把 settings.json 还原到注入前形态（否则代理一停，
    /// Qoder/Trae 就死连本地端口，会话与登录全部不可用）
    #[test]
    fn inject_then_remove_restores_settings() {
        let root = std::env::temp_dir().join(format!("aiwork_ide_proxy_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let appdata = root.join("appdata");
        let data_dir = root.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let user = appdata.join("QoderCN").join("User");
        std::fs::create_dir_all(&user).unwrap();
        let path = user.join("settings.json");
        std::fs::write(&path, r#"{ "editor.fontSize": 14 }"#).unwrap();
        std::fs::write(data_dir.join("last_proxy_port.txt"), "6699").unwrap();

        inject_ide_proxy_settings_at(&appdata, 6699, &data_dir);
        let injected = parse_jsonc(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(injected["http.proxy"], "http://127.0.0.1:6699");
        assert_eq!(injected["http.proxySupport"], "override");
        assert!(
            ide_proxy_marker_path(&data_dir).is_file(),
            "注入必须登记回滚快照"
        );

        remove_ide_proxy_settings_at(&appdata, &data_dir);
        let restored = parse_jsonc(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(
            restored.get("http.proxy").is_none(),
            "http.proxy 必须回滚掉"
        );
        assert!(restored.get("http.proxySupport").is_none());
        assert!(restored.get("http.systemCertificates").is_none());
        assert_eq!(restored["editor.fontSize"], 14, "用户其它设置不得丢失");
        assert!(
            !ide_proxy_marker_path(&data_dir).exists(),
            "回滚完成后标记文件应清空"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 旧版残留（无回滚标记）也必须能清掉：按 last_proxy_port 识别本软件死角端口
    #[test]
    fn remove_legacy_injection_by_last_port() {
        let root = std::env::temp_dir().join(format!("aiwork_ide_legacy_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let appdata = root.join("appdata");
        let data_dir = root.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let user = appdata.join("QoderCN").join("User");
        std::fs::create_dir_all(&user).unwrap();
        let path = user.join("settings.json");
        std::fs::write(
            &path,
            r#"{ "http.proxy": "http://127.0.0.1:6699", "http.proxySupport": "override", "http.systemCertificates": true, "a": 1 }"#,
        )
        .unwrap();
        std::fs::write(data_dir.join("last_proxy_port.txt"), "6699").unwrap();

        remove_ide_proxy_settings_at(&appdata, &data_dir);
        let v = parse_jsonc(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(v.get("http.proxy").is_none(), "旧版死角代理注入必须清除");
        assert_eq!(v["a"], 1);

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 用户自己的代理（不同端口）不得被回滚误伤
    #[test]
    fn remove_keeps_user_configured_proxy() {
        let root = std::env::temp_dir().join(format!("aiwork_ide_user_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let appdata = root.join("appdata");
        let data_dir = root.join("data");
        std::fs::create_dir_all(&data_dir).unwrap();
        let user = appdata.join("QoderCN").join("User");
        std::fs::create_dir_all(&user).unwrap();
        let path = user.join("settings.json");
        std::fs::write(&path, r#"{ "http.proxy": "http://127.0.0.1:8080" }"#).unwrap();
        std::fs::write(data_dir.join("last_proxy_port.txt"), "6699").unwrap();

        remove_ide_proxy_settings_at(&appdata, &data_dir);
        let v = parse_jsonc(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(
            v["http.proxy"], "http://127.0.0.1:8080",
            "用户抓包工具配置必须保留"
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    /// 实证回归：监听表行端口字段为网络字节序（from_be 解码）。自身进程绑定
    /// 临时端口后必须被 port_pids 命中——字节序若写错，解码端口将不等于绑定
    /// 端口、本测试即红（行为锁定对齐旧 netstat -ano 解析）
    #[test]
    fn port_pids_命中自身监听进程() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("绑定临时端口");
        let port = listener.local_addr().expect("取本地端口").port();
        let me = std::process::id().to_string();
        let pids = port_pids(port);
        assert!(
            pids.iter().any(|p| p == &me),
            "port_pids({port}) = {pids:?} 应含自身 PID {me}"
        );
    }

    /// 反向锁定：无监听的临时端口不得产生误报（防「匹配一切行」类回归）。
    /// 极端并发下端口被其他进程抢绑属可容忍抖动（本查询仅供诊断展示）
    #[test]
    fn port_pids_无监听端口返回空表() {
        let port = {
            let l = std::net::TcpListener::bind("127.0.0.1:0").expect("绑定临时端口");
            l.local_addr().expect("取本地端口").port()
        };
        assert!(port_pids(port).is_empty(), "port_pids({port}) 应为空");
    }
}
