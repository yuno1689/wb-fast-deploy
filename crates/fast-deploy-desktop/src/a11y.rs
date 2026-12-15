//! 系统级无障碍与视觉偏好：减弱动效 / 降低透明度 / 高对比度。
//!
//! Apple 的三件套（Reduce Motion / Reduce Transparency / Increase Contrast）在系统里是
//! 用户的一次性设置，应用**必须跟随**，而不是自己再给个开关。这里直接问 Windows：
//! - 减弱动效 ← `SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION)`
//! - 高对比度 ← `SystemParametersInfoW(SPI_GETHIGHCONTRAST)`
//! - 降低透明度 ← 注册表 `Personalize\EnableTransparency`（设置里的"透明效果"开关）
//!
//! 读不到（旧系统、API 失败）就退回"不干预"，绝不让取不到值变成不可用。
//! `FD_*` 环境变量优先，只用于无人值守取证——正常使用永远跟系统走。
//!
//! 为什么不用 windows-sys：这三个都是几十年没变的 Win32 接口，手写 extern 声明
//! 比为一个函数引一整条依赖链更划算，也不会有 crate 版本漂移的风险。

use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Prefs {
    /// 减弱动效：弹簧直接跳到位，不做过渡
    pub reduced_motion: bool,
    /// 降低透明度：毛玻璃降级为不透明材质
    pub reduce_transparency: bool,
    /// 高对比度：描边加重、次级文字压深
    pub high_contrast: bool,
}

impl Prefs {
    /// 取证用：把当前偏好打印成一行，便于核对"真读到了系统设置"
    pub fn describe(&self) -> String {
        format!(
            "reduced_motion={} reduce_transparency={} high_contrast={}",
            self.reduced_motion as u8, self.reduce_transparency as u8, self.high_contrast as u8
        )
    }
}

pub fn prefs() -> Prefs {
    static ONCE: OnceLock<Prefs> = OnceLock::new();
    *ONCE.get_or_init(compute)
}

/// 环境变量优先于系统：`FD_REDUCED_MOTION=1` 之类，空串与 0/false/off 视为关闭
fn env_flag(name: &str) -> Option<bool> {
    match std::env::var(name) {
        Ok(v) => Some(!matches!(v.trim(), "" | "0" | "false" | "off")),
        Err(_) => None,
    }
}

fn compute() -> Prefs {
    let (sys_motion, sys_contrast, sys_transparency) = system_prefs();
    let p = Prefs {
        reduced_motion: env_flag("FD_REDUCED_MOTION").or(sys_motion).unwrap_or(false),
        reduce_transparency: env_flag("FD_REDUCE_TRANSPARENCY").or(sys_transparency).unwrap_or(false),
        high_contrast: env_flag("FD_HIGH_CONTRAST").or(sys_contrast).unwrap_or(false),
    };
    log::info!("无障碍偏好：{}", p.describe());
    p
}

/// 返回 (减弱动效, 高对比度, 降低透明度)；读不到的位置给 None
#[cfg(windows)]
fn system_prefs() -> (Option<bool>, Option<bool>, Option<bool>) {
    use std::ffi::c_void;

    #[link(name = "user32")]
    extern "system" {
        fn SystemParametersInfoW(action: u32, param: u32, data: *mut c_void, win_ini: u32) -> i32;
    }
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            hkey: *mut c_void,
            sub_key: *const u16,
            value: *const u16,
            flags: u32,
            ty: *mut u32,
            data: *mut c_void,
            cb: *mut u32,
        ) -> i32;
    }

    const SPI_GETHIGHCONTRAST: u32 = 0x0042;
    const SPI_GETCLIENTAREAANIMATION: u32 = 0x1042;
    const HCF_HIGHCONTRASTON: u32 = 0x0000_0001;
    const HKEY_CURRENT_USER: usize = 0x8000_0001;
    const RRF_RT_REG_DWORD: u32 = 0x0000_0010;

    /// HIGHCONTRASTW：cbSize 必须由调用方填成结构体大小，否则 API 直接失败
    #[repr(C)]
    struct HighContrastW {
        cb_size: u32,
        flags: u32,
        default_scheme: *mut u16,
    }

    fn wide(s: &str) -> Vec<u16> {
        s.encode_utf16().chain(std::iter::once(0)).collect()
    }

    // 1) 减弱动效：系统"动画效果"关掉时，客户端区域动画也关
    let mut anim: i32 = 1;
    let motion_ok = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            &mut anim as *mut i32 as *mut c_void,
            0,
        ) != 0
    };

    // 2) 高对比度
    let mut hc = HighContrastW {
        cb_size: std::mem::size_of::<HighContrastW>() as u32,
        flags: 0,
        default_scheme: std::ptr::null_mut(),
    };
    let contrast_ok = unsafe {
        SystemParametersInfoW(
            SPI_GETHIGHCONTRAST,
            std::mem::size_of::<HighContrastW>() as u32,
            &mut hc as *mut HighContrastW as *mut c_void,
            0,
        ) != 0
    };

    // 3) 降低透明度：设置 › 个性化 › 颜色 › 透明效果 = 关
    let sub = wide(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize");
    let name = wide("EnableTransparency");
    let mut value: u32 = 1;
    let mut cb: u32 = std::mem::size_of::<u32>() as u32;
    let mut ty: u32 = 0;
    let trans_rc = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER as *mut c_void,
            sub.as_ptr(),
            name.as_ptr(),
            RRF_RT_REG_DWORD,
            &mut ty,
            &mut value as *mut u32 as *mut c_void,
            &mut cb,
        )
    };
    if trans_rc != 0 {
        log::debug!("读取透明效果开关失败，rc={trans_rc}");
    }

    (
        if motion_ok { Some(anim == 0) } else { None },
        if contrast_ok { Some(hc.flags & HCF_HIGHCONTRASTON != 0) } else { None },
        if trans_rc == 0 { Some(value == 0) } else { None },
    )
}

#[cfg(not(windows))]
fn system_prefs() -> (Option<bool>, Option<bool>, Option<bool>) {
    (None, None, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_flag_treats_falsy_words_as_off() {
        std::env::set_var("FD_TEST_FLAG_OFF", "off");
        assert_eq!(env_flag("FD_TEST_FLAG_OFF"), Some(false));
        std::env::set_var("FD_TEST_FLAG_EMPTY", "");
        assert_eq!(env_flag("FD_TEST_FLAG_EMPTY"), Some(false));
        std::env::set_var("FD_TEST_FLAG_ON", "1");
        assert_eq!(env_flag("FD_TEST_FLAG_ON"), Some(true));
        assert_eq!(env_flag("FD_TEST_FLAG_MISSING_XYZ"), None);
    }

    #[test]
    fn prefs_describe_is_stable() {
        let p = Prefs { reduced_motion: true, reduce_transparency: false, high_contrast: true };
        assert_eq!(
            p.describe(),
            "reduced_motion=1 reduce_transparency=0 high_contrast=1"
        );
    }
}
