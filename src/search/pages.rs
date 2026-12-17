//! Windows' settings pages, under their names and what people call them.

pub struct Page {
    /// In English: shown with `tr`, and found by either.
    pub name: &'static str,
    /// Other words for it, with commas between.
    pub also: &'static str,
    pub address: &'static str,
}

const fn page(name: &'static str, also: &'static str, address: &'static str) -> Page {
    Page { name, also, address }
}

pub const PAGES: &[Page] = &[
    page(k!("Settings"), "windows settings,control panel", "ms-settings:"),
    page(k!("Display"), "screen,resolution,scale,monitor", "ms-settings:display"),
    page(k!("Night light"), "blue light,warm", "ms-settings:nightlight"),
    page(k!("Sound"), "volume,speakers,audio,output", "ms-settings:sound"),
    page(k!("Microphone"), "mic,input,recording", crate::taskbar::tray::MIC_SETTINGS),
    page(k!("Volume mixer"), "app volume", "ms-settings:apps-volume"),
    page(k!("Notifications"), "do not disturb,focus", "ms-settings:notifications"),
    page(k!("Power and battery"), "sleep,energy saver,power mode", "ms-settings:powersleep"),
    page(k!("Storage"), "disk space,free up,clean", "ms-settings:storagesense"),
    page(k!("Multitasking"), "snap,desktops,alt tab", "ms-settings:multitasking"),
    page(k!("Clipboard settings"), "clipboard history", "ms-settings:clipboard"),
    page(k!("Remote Desktop"), "rdp", "ms-settings:remotedesktop"),
    page(k!("About this PC"), "pc name,version,ram,processor,specs", "ms-settings:about"),
    page(k!("Bluetooth and devices"), "bluetooth,headphones,pair", "ms-settings:bluetooth"),
    page(k!("Printers and scanners"), "print,scan", "ms-settings:printers"),
    page(k!("Mouse"), "pointer speed,scroll", "ms-settings:mousetouchpad"),
    page(k!("Touchpad"), "gestures,trackpad", "ms-settings:devices-touchpad"),
    page(k!("Typing"), "keyboard,autocorrect", "ms-settings:typing"),
    page(k!("Camera"), "webcam", "ms-settings:camera"),
    page(k!("Network and internet"), "internet,ethernet", "ms-settings:network-status"),
    page(k!("Wi-Fi"), "wifi,wireless", "ms-settings:network-wifi"),
    page(k!("VPN"), "", "ms-settings:network-vpn"),
    page(k!("Mobile hotspot"), "tethering,share internet", "ms-settings:network-mobilehotspot"),
    page(k!("Airplane mode"), "flight mode", "ms-settings:network-airplanemode"),
    page(k!("Data usage"), "", "ms-settings:datausage"),
    page(k!("Background"), "wallpaper,desktop picture", "ms-settings:personalization-background"),
    page(k!("Colors"), "dark mode,light mode,accent,transparency", "ms-settings:colors"),
    page(k!("Themes"), "desktop icons", "ms-settings:themes"),
    page(k!("Lock screen"), "screen saver", "ms-settings:lockscreen"),
    page(k!("Start settings"), "start menu", "ms-settings:personalization-start"),
    page(k!("Taskbar settings"), "taskbar", "ms-settings:taskbar"),
    page(k!("Fonts"), "typeface", "ms-settings:fonts"),
    page(k!("Installed apps"), "uninstall,remove app,programs", "ms-settings:appsfeatures"),
    page(k!("Default apps"), "default browser,open with", "ms-settings:defaultapps"),
    page(k!("Startup apps"), "autostart,open at sign in", "ms-settings:startupapps"),
    page(k!("Your info"), "account,profile picture", "ms-settings:yourinfo"),
    page(k!("Sign-in options"), "password,pin,fingerprint,face", "ms-settings:signinoptions"),
    page(k!("Date and time"), "clock,time zone", "ms-settings:dateandtime"),
    page(k!("Language and region"), "keyboard language", "ms-settings:regionlanguage"),
    page(k!("Game Mode"), "gaming", "ms-settings:gaming-gamemode"),
    page(k!("Accessibility"), "ease of access", "ms-settings:easeofaccess"),
    page(k!("Text size"), "bigger text", "ms-settings:easeofaccess-display"),
    page(k!("Magnifier"), "zoom", "ms-settings:easeofaccess-magnifier"),
    page(k!("Privacy and security"), "permissions", "ms-settings:privacy"),
    page(k!("Windows Security"), "virus,antivirus,defender,firewall", "windowsdefender:"),
    page(k!("Location"), "gps", "ms-settings:privacy-location"),
    page(k!("Windows Update"), "updates", "ms-settings:windowsupdate"),
    page(k!("Recovery"), "reset this pc", "ms-settings:recovery"),
    page(k!("Troubleshoot"), "fix problems", "ms-settings:troubleshoot"),
    page(k!("Activation"), "product key,license", "ms-settings:activation"),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_page_has_a_name_and_an_address_of_its_own() {
        let mut seen = std::collections::HashSet::new();
        for p in PAGES {
            assert!(!p.name.is_empty() && p.address.contains(':'), "{}", p.name);
            assert!(seen.insert(p.address), "{} twice", p.address);
            assert!(p.also.is_empty() || p.also.split(',').all(|w| !w.trim().is_empty() && w.trim() == w), "{}", p.name);
        }
    }
}
