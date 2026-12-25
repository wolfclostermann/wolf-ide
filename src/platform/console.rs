//! Which kind of console `wi` runs in (SPEC §2.1 "Classic console"): it refuses to start in a
//! classic Windows console window (conhost's own window).

/// Whether this process's console is a classic console window. Terminals built on ConPTY (Windows
/// Terminal, WezTerm, VS Code, sshd) give their programs a hidden pseudo-console window, or none.
#[cfg(windows)]
pub fn is_classic() -> bool {
    use windows_sys::Win32::System::Console::GetConsoleWindow;
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClassNameW, IsWindowVisible};

    let mut class = [0u16; 64];
    // SAFETY: plain window queries; the buffer is valid for the length passed.
    let (len, visible) = unsafe {
        let window = GetConsoleWindow();
        if window.is_null() {
            return false;
        }
        (
            GetClassNameW(window, class.as_mut_ptr(), class.len() as i32),
            IsWindowVisible(window) != 0,
        )
    };
    let class = String::from_utf16_lossy(&class[..usize::try_from(len).unwrap_or(0)]);
    classic_window(&class, visible)
}

#[cfg(unix)]
pub fn is_classic() -> bool {
    false
}

/// A classic console's window has conhost's class and is shown (a minimised one counts as shown).
#[cfg_attr(not(windows), allow(dead_code))]
fn classic_window(class: &str, visible: bool) -> bool {
    class == "ConsoleWindowClass" && visible
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_visible_conhost_window_is_classic() {
        assert!(classic_window("ConsoleWindowClass", true));
        assert!(!classic_window("ConsoleWindowClass", false));
        assert!(!classic_window("PseudoConsoleWindow", false));
        assert!(!classic_window("PseudoConsoleWindow", true));
    }
}
