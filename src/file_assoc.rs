//! Windows HKCU 文件关联管理（无需管理员权限）：
//! - 写入 `ThunderMD.Markdown` ProgID、`Applications\ThunderMd.exe` 与 `Capabilities`；
//! - 仅在各扩展名已有默认值为空时写入默认 ProgID，绝不触碰受系统保护的 `UserChoice`；
//! - 启动时自动修复便携版移动后的 exe 路径。

use crate::winutil;
use std::path::PathBuf;
use windows_sys::Win32::Foundation::{CloseHandle, ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE};
use windows_sys::Win32::Security::{
    GetSidSubAuthority, GetSidSubAuthorityCount, GetTokenInformation, TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    TokenIntegrityLevel,
};
use windows_sys::Win32::System::Registry::{
    HKEY, HKEY_CURRENT_USER, KEY_QUERY_VALUE, KEY_SET_VALUE, KEY_WRITE, REG_NONE, REG_SAM_FLAGS, REG_SZ,
    REG_VALUE_TYPE, RegCloseKey, RegCreateKeyExW, RegDeleteTreeW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW,
    RegSetValueExW,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::Shell::{SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify};

pub const PROG_ID: &str = "ThunderMD.Markdown";
pub const APP_REG_NAME: &str = "ThunderMD";
pub const EXTENSIONS: &[&str] = &[".md", ".markdown", ".mdown", ".mkd"];

const PROG_ID_KEY: &str = r"Software\Classes\ThunderMD.Markdown";
const APP_EXE_KEY: &str = r"Software\Classes\Applications\ThunderMd.exe";
const VENDOR_KEY: &str = r"Software\ThunderMD";
const CAPABILITIES_SUBKEY: &str = r"Software\ThunderMD\Capabilities";
const REGISTERED_APPS_KEY: &str = r"Software\RegisteredApplications";
const MD_USER_CHOICE_LATEST_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.md\UserChoiceLatest\ProgId";
const MD_USER_CHOICE_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.md\UserChoice";
const SECURITY_MANDATORY_MEDIUM_RID: u32 = 0x2000;

/// 当前文件关联状态（只读检测，用于 UI 展示）。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum AssocStatus {
    /// 尚未写入 HKCU 注册项
    NotRegistered,
    /// 已写入注册项，但 `.md` 默认程序尚未指向 ThunderMD
    RegisteredPendingDefault,
    /// 已注册且当前 `.md` 默认程序为 ThunderMD
    IsDefault,
}

impl AssocStatus {
    pub fn label(self) -> &'static str {
        match self {
            Self::IsDefault => "已是默认",
            Self::RegisteredPendingDefault => "已注册，等待在系统设置中确认",
            Self::NotRegistered => "未关联",
        }
    }
}

struct RegKey(HKEY);

impl Drop for RegKey {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                RegCloseKey(self.0);
            }
        }
    }
}

/// 查询当前进程的 Windows 完整性级别 RID（如 Low=0x1000、Medium=0x2000、High=0x3000）。
fn current_process_integrity_rid() -> Option<u32> {
    struct TokenGuard(HANDLE);
    impl Drop for TokenGuard {
        fn drop(&mut self) {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }

    unsafe {
        let mut token: HANDLE = std::ptr::null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &raw mut token) == 0 || token.is_null() {
            return None;
        }
        let _guard = TokenGuard(token);

        let mut needed: u32 = 0;
        GetTokenInformation(token, TokenIntegrityLevel, std::ptr::null_mut(), 0, &raw mut needed);
        if (needed as usize) < std::mem::size_of::<TOKEN_MANDATORY_LABEL>() {
            return None;
        }

        let words = (needed as usize).div_ceil(std::mem::size_of::<u64>());
        let mut buf = vec![0u64; words];
        let buf_bytes = (buf.len() * std::mem::size_of::<u64>()) as u32;
        let mut ret_len: u32 = 0;
        if GetTokenInformation(
            token,
            TokenIntegrityLevel,
            buf.as_mut_ptr().cast(),
            buf_bytes,
            &raw mut ret_len,
        ) == 0
            || (ret_len as usize) < std::mem::size_of::<TOKEN_MANDATORY_LABEL>()
        {
            return None;
        }

        let label = &*buf.as_ptr().cast::<TOKEN_MANDATORY_LABEL>();
        let sid = label.Label.Sid;
        if sid.is_null() {
            return None;
        }
        let count_ptr = GetSidSubAuthorityCount(sid);
        if count_ptr.is_null() {
            return None;
        }
        let count = u32::from(*count_ptr);
        if count == 0 {
            return None;
        }
        let rid_ptr = GetSidSubAuthority(sid, count - 1);
        if rid_ptr.is_null() {
            return None;
        }
        Some(*rid_ptr)
    }
}

fn is_low_integrity_rid(rid: Option<u32>) -> bool {
    rid.is_some_and(|r| r < SECURITY_MANDATORY_MEDIUM_RID)
}

fn format_reg_error_with_rid(base: String, rc: u32, integrity_rid: Option<u32>) -> String {
    if rc != ERROR_ACCESS_DENIED {
        return base;
    }
    if is_low_integrity_rid(integrity_rid) {
        format!(
            "{base}\n\n原因：当前进程处于 Windows「低完整性（Low Integrity）」受限模式，系统禁止写入 HKCU 注册表。\n\
             常见于从被沙箱标记过的目录（如 CodexSandbox）直接运行 exe。\n\
             解决：将 ThunderMd.exe 复制到普通目录运行，或执行 icacls \"<路径>\" /setintegritylevel Medium 后重启。"
        )
    } else {
        format!("{base}\n\n提示：系统返回“拒绝访问”，可能是安全软件拦截了注册表写入，或当前账户缺少写权限。")
    }
}

fn format_reg_error(base: String, rc: u32) -> String {
    format_reg_error_with_rid(base, rc, current_process_integrity_rid())
}

fn reg_create_key(subkey: &str) -> Result<RegKey, String> {
    let subkey_w = winutil::to_wide_nul(subkey);
    let mut handle: HKEY = std::ptr::null_mut();
    let rc = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            0,
            std::ptr::null(),
            0,
            KEY_WRITE,
            std::ptr::null(),
            &raw mut handle,
            std::ptr::null_mut(),
        )
    };
    if rc == ERROR_SUCCESS {
        Ok(RegKey(handle))
    } else {
        Err(format_reg_error(
            format!("创建注册表项失败（HKCU\\{subkey}，错误码 {rc}）"),
            rc,
        ))
    }
}

fn reg_open_key(subkey: &str, access: REG_SAM_FLAGS) -> Result<Option<RegKey>, String> {
    let subkey_w = winutil::to_wide_nul(subkey);
    let mut handle: HKEY = std::ptr::null_mut();
    let rc = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, subkey_w.as_ptr(), 0, access, &raw mut handle) };
    if rc == ERROR_SUCCESS {
        Ok(Some(RegKey(handle)))
    } else if rc == ERROR_FILE_NOT_FOUND {
        Ok(None)
    } else {
        Err(format_reg_error(
            format!("打开注册表项失败（HKCU\\{subkey}，错误码 {rc}）"),
            rc,
        ))
    }
}

fn reg_set_sz(key: &RegKey, name: Option<&str>, val: &str) -> Result<(), String> {
    let name_w = name.map(winutil::to_wide_nul);
    let name_ptr = name_w.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
    let data_w = winutil::to_wide_nul(val);
    let cb_data = (data_w.len() * std::mem::size_of::<u16>()) as u32;
    let rc = unsafe { RegSetValueExW(key.0, name_ptr, 0, REG_SZ, data_w.as_ptr().cast(), cb_data) };
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format_reg_error(format!("写入注册表字符串值失败（错误码 {rc}）"), rc))
    }
}

fn reg_set_none(key: &RegKey, name: &str) -> Result<(), String> {
    let name_w = winutil::to_wide_nul(name);
    let rc = unsafe { RegSetValueExW(key.0, name_w.as_ptr(), 0, REG_NONE, std::ptr::null(), 0) };
    if rc == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(format_reg_error(
            format!("写入注册表空值失败（{name}，错误码 {rc}）"),
            rc,
        ))
    }
}

fn reg_query_sz(subkey: &str, name: Option<&str>) -> Option<String> {
    let key = reg_open_key(subkey, KEY_QUERY_VALUE).ok()??;
    let name_w = name.map(winutil::to_wide_nul);
    let name_ptr = name_w.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
    let mut val_type: REG_VALUE_TYPE = 0;
    let mut cb_data: u32 = 0;
    let rc = unsafe {
        RegQueryValueExW(
            key.0,
            name_ptr,
            std::ptr::null(),
            &raw mut val_type,
            std::ptr::null_mut(),
            &raw mut cb_data,
        )
    };
    if rc != ERROR_SUCCESS || val_type != REG_SZ || cb_data == 0 {
        return None;
    }
    let u16_len = (cb_data as usize).div_ceil(2);
    let mut buf = vec![0u16; u16_len];
    let mut actual_bytes = (buf.len() * 2) as u32;
    let rc = unsafe {
        RegQueryValueExW(
            key.0,
            name_ptr,
            std::ptr::null(),
            &raw mut val_type,
            buf.as_mut_ptr().cast(),
            &raw mut actual_bytes,
        )
    };
    if rc != ERROR_SUCCESS || val_type != REG_SZ {
        return None;
    }
    let chars = (actual_bytes as usize / 2).min(buf.len());
    let slice = &buf[..chars];
    let end = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
    Some(String::from_utf16_lossy(&slice[..end]))
}

fn reg_delete_tree_if_exists(subkey: &str) -> Result<(), String> {
    let subkey_w = winutil::to_wide_nul(subkey);
    let rc = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, subkey_w.as_ptr()) };
    if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format_reg_error(
            format!("删除注册表树失败（HKCU\\{subkey}，错误码 {rc}）"),
            rc,
        ))
    }
}

fn reg_delete_value_if_exists(subkey: &str, name: Option<&str>) -> Result<(), String> {
    let Some(key) = reg_open_key(subkey, KEY_SET_VALUE)? else {
        return Ok(());
    };
    let name_w = name.map(winutil::to_wide_nul);
    let name_ptr = name_w.as_ref().map_or(std::ptr::null(), |v| v.as_ptr());
    let rc = unsafe { RegDeleteValueW(key.0, name_ptr) };
    if rc == ERROR_SUCCESS || rc == ERROR_FILE_NOT_FOUND {
        Ok(())
    } else {
        Err(format_reg_error(
            format!("删除注册表值失败（HKCU\\{subkey}，错误码 {rc}）"),
            rc,
        ))
    }
}

fn notify_assoc_changed() {
    unsafe {
        SHChangeNotify(
            SHCNE_ASSOCCHANGED as i32,
            SHCNF_IDLIST,
            std::ptr::null(),
            std::ptr::null(),
        );
    }
}

fn current_exe_clean_str() -> Result<String, String> {
    let raw: PathBuf = std::env::current_exe().map_err(|e| format!("无法获取当前程序路径：{e}"))?;
    Ok(winutil::clean_path(&raw).to_string_lossy().into_owned())
}

pub fn format_open_command(exe_path: &str) -> String {
    format!("\"{exe_path}\" \"%1\"")
}

pub fn format_default_icon(exe_path: &str) -> String {
    format!("\"{exe_path}\",0")
}

fn needs_command_refresh(existing_cmd: Option<&str>, expected_cmd: &str) -> bool {
    match existing_cmd {
        Some(cur) => !cur.trim().eq_ignore_ascii_case(expected_cmd.trim()),
        None => true,
    }
}

fn write_prog_id_and_app_paths(exe_path: &str) -> Result<(), String> {
    let icon_val = format_default_icon(exe_path);
    let cmd_val = format_open_command(exe_path);

    // 1. HKCU\Software\Classes\ThunderMD.Markdown
    let prog_key = reg_create_key(PROG_ID_KEY)?;
    reg_set_sz(&prog_key, None, "Markdown 文档")?;
    reg_set_sz(&prog_key, Some("FriendlyTypeName"), "Markdown 文档")?;

    let prog_icon = reg_create_key(&format!(r"{PROG_ID_KEY}\DefaultIcon"))?;
    reg_set_sz(&prog_icon, None, &icon_val)?;

    let prog_cmd = reg_create_key(&format!(r"{PROG_ID_KEY}\shell\open\command"))?;
    reg_set_sz(&prog_cmd, None, &cmd_val)?;

    // 2. HKCU\Software\Classes\Applications\ThunderMd.exe
    let app_key = reg_create_key(APP_EXE_KEY)?;
    reg_set_sz(&app_key, Some("FriendlyAppName"), APP_REG_NAME)?;

    let app_icon = reg_create_key(&format!(r"{APP_EXE_KEY}\DefaultIcon"))?;
    reg_set_sz(&app_icon, None, &icon_val)?;

    let app_cmd = reg_create_key(&format!(r"{APP_EXE_KEY}\shell\open\command"))?;
    reg_set_sz(&app_cmd, None, &cmd_val)?;

    let supported = reg_create_key(&format!(r"{APP_EXE_KEY}\SupportedTypes"))?;
    for ext in EXTENSIONS {
        reg_set_sz(&supported, Some(ext), "")?;
    }

    Ok(())
}

/// 将 ThunderMD 注册到 HKCU 文件关联（不需要管理员权限）。
/// 绝不写或删 `Explorer\FileExts\...\UserChoice`。
pub fn register_file_association() -> Result<(), String> {
    let exe = current_exe_clean_str()?;
    write_prog_id_and_app_paths(&exe)?;

    // 3. 扩展名 OpenWithProgids（仅在默认值为空时补写 ProgID，不覆盖其他程序数据）
    for ext in EXTENSIONS {
        let ext_key_path = format!(r"Software\Classes\{ext}");
        let ext_key = reg_create_key(&ext_key_path)?;
        let cur_default = reg_query_sz(&ext_key_path, None);
        if cur_default.as_deref().is_none_or(|s| s.trim().is_empty()) {
            reg_set_sz(&ext_key, None, PROG_ID)?;
        }
        let owp = reg_create_key(&format!(r"{ext_key_path}\OpenWithProgids"))?;
        reg_set_none(&owp, PROG_ID)?;
    }

    // 4. Capabilities 与 RegisteredApplications（供 Windows 默认应用设置页识别）
    let cap_key = reg_create_key(CAPABILITIES_SUBKEY)?;
    reg_set_sz(&cap_key, Some("ApplicationName"), APP_REG_NAME)?;
    reg_set_sz(&cap_key, Some("ApplicationDescription"), "极速原生 Markdown 编辑器")?;

    let fa_key = reg_create_key(&format!(r"{CAPABILITIES_SUBKEY}\FileAssociations"))?;
    for ext in EXTENSIONS {
        reg_set_sz(&fa_key, Some(ext), PROG_ID)?;
    }

    let reg_apps = reg_create_key(REGISTERED_APPS_KEY)?;
    reg_set_sz(&reg_apps, Some(APP_REG_NAME), CAPABILITIES_SUBKEY)?;

    notify_assoc_changed();
    Ok(())
}

/// 引导用户在 Windows 系统设置中将 ThunderMD 设为默认应用。
///
/// 选用 `ms-settings:defaultapps?registeredAppUser=ThunderMD`（失败时回退 `ms-settings:defaultapps`），
/// 而不是 `SHOpenWithDialog`，理由如下：
/// 1. 在 Windows 11 上可直接定位到 ThunderMD 的专属默认应用页面，用户一次即可勾选 `.md`/`.markdown`/`.mdown`/`.mkd` 全部扩展名；
/// 2. 相比 `SHOpenWithDialog`（需绑定单个扩展名或实际执行打开动作，且为阻塞式系统模态框），URI 跳转在 Windows 10/11 均稳定可靠且不阻塞主窗口。
pub fn prompt_user_choose_default() -> Result<(), String> {
    winutil::open_default("ms-settings:defaultapps?registeredAppUser=ThunderMD")
        .or_else(|_| winutil::open_default("ms-settings:defaultapps"))
}

/// 仅删除 ThunderMD 自己写入的 HKCU 注册表键与值，绝不触碰 `UserChoice` 或其他程序数据。
pub fn unregister_file_association() -> Result<(), String> {
    reg_delete_tree_if_exists(PROG_ID_KEY)?;
    reg_delete_tree_if_exists(APP_EXE_KEY)?;
    reg_delete_tree_if_exists(VENDOR_KEY)?;
    reg_delete_value_if_exists(REGISTERED_APPS_KEY, Some(APP_REG_NAME))?;

    for ext in EXTENSIONS {
        let ext_key_path = format!(r"Software\Classes\{ext}");
        reg_delete_value_if_exists(&format!(r"{ext_key_path}\OpenWithProgids"), Some(PROG_ID))?;
        if let Some(cur) = reg_query_sz(&ext_key_path, None)
            && cur.eq_ignore_ascii_case(PROG_ID)
        {
            reg_delete_value_if_exists(&ext_key_path, None)?;
        }
    }

    notify_assoc_changed();
    Ok(())
}

/// 检测 ThunderMD 是否已写入基础 HKCU 文件关联。
pub fn is_registered() -> bool {
    let cmd_ok =
        reg_query_sz(&format!(r"{PROG_ID_KEY}\shell\open\command"), None).is_some_and(|s| !s.trim().is_empty());
    let cap_ok = reg_query_sz(REGISTERED_APPS_KEY, Some(APP_REG_NAME)).is_some_and(|s| !s.trim().is_empty());
    cmd_ok && cap_ok
}

/// 只读判断当前系统是否已将 `.md` 默认关联到 ThunderMD。
/// 兼容 Windows 11 24H2+ 的 `UserChoiceLatest\ProgId` 与旧版 `UserChoice`。
pub fn is_default_for_md() -> bool {
    if let Some(prog) = reg_query_sz(MD_USER_CHOICE_LATEST_KEY, Some("ProgId")) {
        return prog.eq_ignore_ascii_case(PROG_ID);
    }
    if let Some(prog) = reg_query_sz(MD_USER_CHOICE_KEY, Some("ProgId")) {
        return prog.eq_ignore_ascii_case(PROG_ID);
    }
    reg_query_sz(r"Software\Classes\.md", None).is_some_and(|p| p.eq_ignore_ascii_case(PROG_ID))
}

/// 查询当前完整关联状态（供设置面板展示）。
pub fn query_status() -> AssocStatus {
    if !is_registered() {
        AssocStatus::NotRegistered
    } else if is_default_for_md() {
        AssocStatus::IsDefault
    } else {
        AssocStatus::RegisteredPendingDefault
    }
}

/// 便携版 exe 移动路径后，在启动时静默刷新自己名下的命令与图标路径。
pub fn refresh_exe_path_if_registered() {
    if !is_registered() {
        return;
    }
    let Ok(exe) = current_exe_clean_str() else {
        return;
    };
    let expected_cmd = format_open_command(&exe);
    let existing_prog_cmd = reg_query_sz(&format!(r"{PROG_ID_KEY}\shell\open\command"), None);
    let existing_app_cmd = reg_query_sz(&format!(r"{APP_EXE_KEY}\shell\open\command"), None);
    if (needs_command_refresh(existing_prog_cmd.as_deref(), &expected_cmd)
        || needs_command_refresh(existing_app_cmd.as_deref(), &expected_cmd))
        && write_prog_id_and_app_paths(&exe).is_ok()
    {
        notify_assoc_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_and_icon_formatting_quotes_paths_with_spaces() {
        let exe = r"C:\Program Files\ThunderMD\ThunderMd.exe";
        assert_eq!(
            format_open_command(exe),
            r#""C:\Program Files\ThunderMD\ThunderMd.exe" "%1""#
        );
        assert_eq!(
            format_default_icon(exe),
            r#""C:\Program Files\ThunderMD\ThunderMd.exe",0"#
        );
    }

    #[test]
    fn command_refresh_check_handles_case_and_moved_exe() {
        let expected = format_open_command(r"D:\Portable\ThunderMD\ThunderMd.exe");
        assert!(!needs_command_refresh(
            Some(r#""d:\portable\thundermd\thundermd.exe" "%1""#),
            &expected
        ));
        assert!(needs_command_refresh(
            Some(r#""C:\OldDir\ThunderMd.exe" "%1""#),
            &expected
        ));
        assert!(needs_command_refresh(None, &expected));
    }

    #[test]
    fn assoc_status_labels_match_expected_copy() {
        assert_eq!(AssocStatus::IsDefault.label(), "已是默认");
        assert_eq!(
            AssocStatus::RegisteredPendingDefault.label(),
            "已注册，等待在系统设置中确认"
        );
        assert_eq!(AssocStatus::NotRegistered.label(), "未关联");
    }

    #[test]
    fn access_denied_error_explains_low_integrity_and_normal_cases() {
        let base = "创建注册表项失败（HKCU\\Software\\Classes\\ThunderMD.Markdown，错误码 5）".to_string();

        let low = format_reg_error_with_rid(base.clone(), ERROR_ACCESS_DENIED, Some(0x1000));
        assert!(low.contains("低完整性"));
        assert!(low.contains("setintegritylevel Medium"));

        let med = format_reg_error_with_rid(base.clone(), ERROR_ACCESS_DENIED, Some(0x2000));
        assert!(!med.contains("低完整性"));
        assert!(med.contains("拒绝访问"));

        let other = format_reg_error_with_rid("其他错误".to_string(), 2, Some(0x1000));
        assert_eq!(other, "其他错误");
    }

    #[test]
    fn current_process_integrity_rid_is_readable() {
        let rid = current_process_integrity_rid();
        assert!(rid.is_some(), "should be able to query current process integrity RID");
    }
}
