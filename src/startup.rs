use std::path::Path;

const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const VALUE_NAME: &str = "AgyIsland";

fn command_for(executable: &Path) -> String {
    format!("\"{}\" --hidden", executable.display())
}

pub fn enabled() -> bool {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(RUN_KEY)
        .and_then(|key| key.get_value::<String, _>(VALUE_NAME))
        .is_ok()
}

pub fn set_enabled(enable: bool) -> Result<(), String> {
    use winreg::enums::HKEY_CURRENT_USER;
    use winreg::RegKey;

    let hkcu = RegKey::predef(HKEY_CURRENT_USER);
    let (key, _) = hkcu
        .create_subkey(RUN_KEY)
        .map_err(|error| format!("cannot open HKCU\\{RUN_KEY}: {error}"))?;

    if enable {
        let executable = std::env::current_exe()
            .map_err(|error| format!("cannot locate executable: {error}"))?;
        key.set_value(VALUE_NAME, &command_for(&executable))
            .map_err(|error| format!("cannot enable startup: {error}"))
    } else {
        match key.delete_value(VALUE_NAME) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(format!("cannot disable startup: {error}")),
        }
    }
}

pub fn refresh_enabled_path() -> Result<(), String> {
    if enabled() {
        set_enabled(true)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quotes_run_key_path() {
        assert_eq!(
            command_for(Path::new(r"C:\Apps\agy-island.exe")),
            r#""C:\Apps\agy-island.exe" --hidden"#
        );
    }
}
