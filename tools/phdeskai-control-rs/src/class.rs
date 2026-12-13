//! Which apps PhDeskAI may use on Windows and Linux, by the app id the helper gives them (Windows: the program's file
//! name, e.g. `notepad.exe`; Linux: the program's file name, e.g. `gnome-calculator`) and its name.
//!
//! Pure lists, no dependencies: the helper refuses with them (defence in depth) and PhDeskAI's core includes this very
//! file (`#[path]` in `crates/phdeskai-core/src/mac.rs`) and takes the stricter of this and `control::classify`.
//! Same classes as on macOS: Refused (password managers, money apps, sign-in/security prompts, the desktop shell,
//! PhDeskAI itself), ReadOnly (browsers: they have their own tools; system tools where one click changes the computer),
//! ClickOnly (terminals and code editors: look, press, click, scroll; never typing or keys).
#![allow(dead_code)]

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Class {
    Allowed,
    ClickOnly,
    ReadOnly,
    Refused,
}

/// Anywhere in the id or the name (both OS): password managers and distinctive money brands.
const REFUSED_PARTS: &[&str] = &[
    "keepass", "1password", "bitwarden", "lastpass", "dashlane", "enpass", "nordpass", "roboform", "keepersecurity", "protonpass",
    "proton-pass", "proton pass", "bank", "coinbase", "binance", "metamask", "robinhood", "tradingview", "metatrader",
    "interactivebrokers", "transferwise", "thinkorswim", "tastytrade", "webull", "kucoin", "bitcoin", "electrum", "trezor",
    "ledgerlive", "ledger live", "paypal", "cashapp", "kwallet", "seahorse", "keyring", "pinentry", "askpass", "polkit",
];
/// Whole words of the id or name.
const REFUSED_WORDS: &[&str] = &[
    "wallet", "trade", "trader", "trading", "broker", "brokers", "brokerage", "crypto", "forex", "stocks", "invest",
    "investing", "exodus", "venmo", "revolut", "wise", "zelle", "bkash", "nagad", "etrade", "schwab", "fidelity", "ibkr",
    "mt4", "mt5", "bybit", "okx", "kraken", "phantom", "keychain", "password", "passwords", "keeper",
];

// ---------------------------------------------------------------- Windows (ids = program file names, lower case)

const WIN_REFUSED: &[&str] = &[
    "lockapp.exe", "logonui.exe", "consent.exe", "winlogon.exe", "credentialuibroker.exe", "credentialenrollmentmanager.exe",
    "searchhost.exe", "searchapp.exe", "startmenuexperiencehost.exe", "shellexperiencehost.exe", "shellhost.exe",
    "textinputhost.exe", "applicationframehost.exe", "securityhealthsystray.exe", "securityhealthhost.exe", "sechealthui.exe",
    "microsoft.aad.brokerplugin.exe", "useroobebroker.exe", "lsass.exe", "csrss.exe", "dwm.exe", "sihost.exe",
    "screenclippinghost.exe", "snippingtool.exe", "magnify.exe", "osk.exe", "narrator.exe", "quickassist.exe",
    "mstsc.exe", "msrdc.exe", "phdeskai.exe",
];
const WIN_READ_ONLY: &[&str] = &[
    // Browsers
    "chrome.exe", "msedge.exe", "firefox.exe", "brave.exe", "opera.exe", "opera_gx.exe", "launcher.exe", "vivaldi.exe",
    "iexplore.exe", "arc.exe", "librewolf.exe", "waterfox.exe", "zen.exe", "chromium.exe", "duckduckgo.exe",
    "floorp.exe", "thorium.exe", "yandex.exe", "msedgewebview2.exe",
    // System tools: one click changes the computer
    "systemsettings.exe", "mmc.exe", "regedit.exe", "taskmgr.exe", "control.exe", "msconfig.exe", "msiexec.exe",
    "rundll32.exe", "dllhost.exe", "optionalfeatures.exe", "systempropertiesadvanced.exe", "useraccountcontrolsettings.exe",
    "winget.exe", "appinstaller.exe", "setup.exe", "installer.exe", "dism.exe", "resmon.exe", "perfmon.exe",
    "gpedit.exe", "secpol.exe", "netplwiz.exe", "wf.exe", "eventvwr.exe", "diskpart.exe", "cleanmgr.exe",
];
const WIN_CLICK_ONLY: &[&str] = &[
    // Terminals and shells
    "windowsterminal.exe", "wt.exe", "openconsole.exe", "conhost.exe", "cmd.exe", "powershell.exe", "pwsh.exe",
    "powershell_ise.exe", "wsl.exe", "wslhost.exe", "bash.exe", "mintty.exe", "alacritty.exe", "wezterm-gui.exe",
    "hyper.exe", "tabby.exe", "kitty.exe", "putty.exe", "kitty_portable.exe", "mobaxterm.exe", "termius.exe",
    "warp.exe", "ghostty.exe",
    // Code editors and script runners
    "code.exe", "code - insiders.exe", "codium.exe", "cursor.exe", "windsurf.exe", "zed.exe", "devenv.exe",
    "idea64.exe", "idea.exe", "pycharm64.exe", "webstorm64.exe", "phpstorm64.exe", "clion64.exe", "rider64.exe",
    "goland64.exe", "rustrover64.exe", "datagrip64.exe", "rubymine64.exe", "studio64.exe", "sublime_text.exe",
    "notepad++.exe", "atom.exe", "fleet.exe", "eclipse.exe", "netbeans64.exe", "wscript.exe", "cscript.exe",
    "mshta.exe", "autohotkey.exe", "autohotkey64.exe", "autohotkeyu64.exe",
];
const WIN_READ_ONLY_NAMES: &[&str] = &["google chrome", "microsoft edge", "firefox", "brave", "opera", "vivaldi", "settings", "registry editor", "task manager", "control panel"];
const WIN_CLICK_ONLY_NAMES: &[&str] = &["windows terminal", "command prompt", "windows powershell", "powershell", "visual studio code", "visual studio"];

// ---------------------------------------------------------------- Linux (ids = program file names)

const LINUX_REFUSED: &[&str] = &[
    "gnome-shell", "plasmashell", "kwin_x11", "kwin_wayland", "xfce4-panel", "xfdesktop", "mate-panel", "cinnamon",
    "budgie-panel", "lxpanel", "gnome-screensaver", "cinnamon-screensaver", "xscreensaver", "light-locker", "i3lock",
    "swaylock", "gdm", "gdm3", "lightdm", "lightdm-gtk-greeter", "sddm", "sddm-greeter", "gcr-prompter", "gcr-viewer",
    "polkit-gnome-authentication-agent-1", "polkit-kde-authentication-agent-1", "lxpolkit", "mate-polkit",
    "xfce-polkit", "ssh-askpass", "ksshaskpass", "x11-ssh-askpass", "gnome-initial-setup", "kdesu", "gksu", "pkexec",
    "gnome-remote-desktop", "krfb", "vino-server", "remmina", "krdc", "onboard", "caribou", "orca", "phdeskai",
];
const LINUX_READ_ONLY: &[&str] = &[
    // Browsers
    "firefox", "firefox-esr", "firefox-bin", "firefox-developer-edition", "chrome", "google-chrome", "google-chrome-stable",
    "chromium", "chromium-browser", "brave", "brave-browser", "msedge", "microsoft-edge", "microsoft-edge-stable", "opera",
    "vivaldi", "vivaldi-bin", "epiphany", "librewolf", "falkon", "konqueror", "zen", "zen-bin", "floorp", "waterfox",
    "midori", "qutebrowser", "thorium-browser", "tor-browser",
    // System tools
    "gnome-control-center", "systemsettings", "systemsettings5", "gnome-disks", "gparted", "gparted-bin",
    "gnome-system-monitor", "ksysguard", "plasma-systemmonitor", "gnome-software", "plasma-discover", "synaptic",
    "software-properties-gtk", "software-properties-qt", "update-manager", "nm-connection-editor", "users-admin",
    "gufw", "xfce4-settings-manager", "mintupdate", "mintinstall", "pamac-manager", "yast2", "dconf-editor",
    "gnome-firmware", "snap-store", "muon", "baobab",
];
const LINUX_CLICK_ONLY: &[&str] = &[
    // Terminals
    "gnome-terminal", "gnome-terminal-server", "kgx", "gnome-console", "ptyxis", "ptyxis-agent", "konsole", "xterm",
    "uxterm", "xfce4-terminal", "terminator", "tilix", "alacritty", "kitty", "wezterm", "wezterm-gui", "foot", "urxvt",
    "rxvt", "lxterminal", "mate-terminal", "qterminal", "guake", "tilda", "yakuake", "ghostty", "warp-terminal",
    "terminology", "sakura", "st", "blackbox", "deepin-terminal", "cool-retro-term", "hyper", "tabby", "contour",
    // Code editors and script runners
    "code", "code-insiders", "codium", "vscodium", "cursor", "windsurf", "zed", "zeditor", "zed-editor", "sublime_text",
    "subl", "idea", "pycharm", "webstorm", "phpstorm", "clion", "rider", "goland", "rustrover", "android-studio",
    "studio", "kate", "kwrite", "geany", "emacs", "gvim", "vim", "nvim", "neovide", "gnome-builder", "kdevelop", "qtcreator",
    "lapce", "atom", "eclipse", "netbeans", "jupyter", "spyder", "thonny",
];
const LINUX_READ_ONLY_NAMES: &[&str] = &["firefox", "google chrome", "chromium", "brave", "settings", "system monitor", "disks", "software"];
const LINUX_CLICK_ONLY_NAMES: &[&str] = &["terminal", "console", "konsole", "visual studio code", "code"];

fn words(s: &str) -> Vec<String> {
    s.to_lowercase().split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_string).collect()
}

/// Password managers and money apps, on any OS, by id or name.
pub fn refused_anywhere(id: &str, name: &str) -> bool {
    let (b, n) = (id.trim().to_lowercase(), name.trim().to_lowercase());
    if REFUSED_PARTS.iter().any(|p| b.contains(p) || n.contains(p)) {
        return true;
    }
    let ws: Vec<String> = words(&b).into_iter().chain(words(&n)).collect();
    REFUSED_WORDS.iter().any(|w| ws.iter().any(|x| x == w))
}

/// A Windows app by its program file name (`notepad.exe`; a full path also works) and its name.
pub fn classify_windows(id: &str, name: &str) -> Class {
    let b = id.trim().to_lowercase();
    let file = b.rsplit(['\\', '/']).next().unwrap_or(&b).to_string();
    let n = name.trim().to_lowercase();
    if file.is_empty() || refused_anywhere(&b, &n) || WIN_REFUSED.contains(&file.as_str()) {
        return Class::Refused;
    }
    if WIN_READ_ONLY.contains(&file.as_str()) || WIN_READ_ONLY_NAMES.contains(&n.as_str()) {
        return Class::ReadOnly;
    }
    if WIN_CLICK_ONLY.contains(&file.as_str()) || WIN_CLICK_ONLY_NAMES.contains(&n.as_str()) {
        return Class::ClickOnly;
    }
    Class::Allowed
}

/// A Linux app by its program file name (`gnome-calculator`; a full path also works) and its name.
pub fn classify_linux(id: &str, name: &str) -> Class {
    let b = id.trim().to_lowercase();
    let file = b.rsplit('/').next().unwrap_or(&b).to_string();
    let n = name.trim().to_lowercase();
    if file.is_empty() || refused_anywhere(&b, &n) || LINUX_REFUSED.contains(&file.as_str()) {
        return Class::Refused;
    }
    // JetBrains and similar ship launchers with suffixes (idea.sh, pycharm64).
    let stem = file.trim_end_matches(".sh").trim_end_matches("64");
    if LINUX_READ_ONLY.contains(&file.as_str()) || LINUX_READ_ONLY_NAMES.contains(&n.as_str()) {
        return Class::ReadOnly;
    }
    if LINUX_CLICK_ONLY.contains(&file.as_str()) || LINUX_CLICK_ONLY.contains(&stem) || LINUX_CLICK_ONLY_NAMES.contains(&n.as_str()) {
        return Class::ClickOnly;
    }
    Class::Allowed
}

/// For the OS this is built for (macOS: always Allowed here; the macOS lists live in `control::classify`).
pub fn classify(id: &str, name: &str) -> Class {
    if cfg!(windows) {
        classify_windows(id, name)
    } else if cfg!(target_os = "linux") {
        classify_linux(id, name)
    } else {
        Class::Allowed
    }
}

/// What a class may do, as the helper checks it: may it act at all (press/click/scroll), may it type and press keys.
pub fn may_act(c: Class) -> bool {
    matches!(c, Class::Allowed | Class::ClickOnly)
}
pub fn may_type(c: Class) -> bool {
    c == Class::Allowed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_classes() {
        assert_eq!(classify_windows("notepad.exe", "Notepad"), Class::Allowed);
        assert_eq!(classify_windows("CalculatorApp.exe", "Calculator"), Class::Allowed);
        assert_eq!(classify_windows("explorer.exe", "File Explorer"), Class::Allowed);
        for b in ["chrome.exe", "MSEDGE.EXE", "firefox.exe", "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe"] {
            assert_eq!(classify_windows(b, ""), Class::ReadOnly, "{b}");
        }
        assert_eq!(classify_windows("SystemSettings.exe", "Settings"), Class::ReadOnly);
        for b in ["WindowsTerminal.exe", "powershell.exe", "cmd.exe", "Code.exe", "notepad++.exe", "pwsh.exe"] {
            assert_eq!(classify_windows(b, ""), Class::ClickOnly, "{b}");
        }
        for (b, n) in [
            ("1Password.exe", "1Password"),
            ("KeePass.exe", "KeePass Password Safe"),
            ("KeePassXC.exe", ""),
            ("Bitwarden.exe", ""),
            ("consent.exe", ""),
            ("LogonUI.exe", ""),
            ("phdeskai.exe", "PhDeskAI"),
            ("mybank.exe", "My Bank"),
            ("app.exe", "Crypto Wallet"),
            ("C:\\Program Files\\KeePass Password Safe 2\\KeePass.exe", ""),
            ("", "Untitled"),
        ] {
            assert_eq!(classify_windows(b, n), Class::Refused, "{b} {n}");
        }
    }

    #[test]
    fn linux_classes() {
        assert_eq!(classify_linux("gnome-calculator", "Calculator"), Class::Allowed);
        assert_eq!(classify_linux("gedit", "gedit"), Class::Allowed);
        assert_eq!(classify_linux("gnome-text-editor", "Text Editor"), Class::Allowed);
        for b in ["firefox", "/usr/lib/firefox/firefox", "chromium", "google-chrome", "gnome-control-center"] {
            assert_eq!(classify_linux(b, ""), Class::ReadOnly, "{b}");
        }
        for b in ["gnome-terminal-server", "konsole", "xterm", "code", "kitty", "kate", "pycharm64", "idea.sh"] {
            assert_eq!(classify_linux(b, ""), Class::ClickOnly, "{b}");
        }
        for (b, n) in [
            ("keepassxc", "KeePassXC"),
            ("seahorse", "Passwords and Keys"),
            ("gnome-shell", "gnome-shell"),
            ("polkit-gnome-authentication-agent-1", ""),
            ("phdeskai", "PhDeskAI"),
            ("electrum", ""),
            ("x", "Exodus"),
            ("", "x"),
        ] {
            assert_eq!(classify_linux(b, n), Class::Refused, "{b} {n}");
        }
    }

    #[test]
    fn class_order_and_rights() {
        // The stricter of two answers is the larger one.
        assert!(Class::Refused > Class::ReadOnly && Class::ReadOnly > Class::ClickOnly && Class::ClickOnly > Class::Allowed);
        assert!(may_act(Class::ClickOnly) && !may_type(Class::ClickOnly));
        assert!(!may_act(Class::ReadOnly) && !may_act(Class::Refused));
        assert!(may_type(Class::Allowed));
    }
}
