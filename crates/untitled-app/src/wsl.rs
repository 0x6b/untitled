use std::process::Command;

pub(crate) fn is_host(host: &str) -> bool {
    host.eq_ignore_ascii_case("wsl.localhost") || host.eq_ignore_ascii_case("wsl$")
}

pub fn directory_args(dir: &str) -> Vec<String> {
    let dir = dir.strip_prefix(r"\\?\").unwrap_or(dir);
    if let Some(unc) = dir.strip_prefix(r"UNC\").or_else(|| dir.strip_prefix(r"\\"))
        && let Some((host, share)) = unc.split_once('\\')
        && is_host(host)
    {
        let (distro, tail) = share.split_once('\\').unwrap_or((share, ""));
        return vec![
            "--distribution".into(),
            distro.into(),
            "--cd".into(),
            format!("/{}", tail.replace('\\', "/")),
        ];
    }
    vec!["--cd".into(), dir.into()]
}

pub(crate) fn shell_command(dir: &str, script: &str) -> Command {
    let mut command = Command::new("wsl.exe");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW; all streams are redirected.
    }
    command.env("WSL_UTF8", "1"); // WSL's own diagnostics otherwise default to UTF-16.
    command
        .args(directory_args(dir))
        .args(["--exec", "/bin/sh", "-c", script]);
    command
}

#[test]
fn wsl_uses_native_cd_and_preserves_distro_and_spaces() {
    assert_eq!(directory_args(r"\\?\D:\notes & drafts"), ["--cd", r"D:\notes & drafts"]);
    assert_eq!(
        directory_args(r"\\?\UNC\wsl.localhost\Debian\home\日本 語"),
        ["--distribution", "Debian", "--cd", "/home/日本 語"]
    );
    assert_eq!(directory_args(r"\\wsl$\Ubuntu"), ["--distribution", "Ubuntu", "--cd", "/"]);
}

#[test]
fn wsl_runs_the_whole_script_as_one_shell_argument() {
    let script = r#"printf '%s\n' "a & b" 'literal $HOME' | sort -u"#;
    let command = shell_command(r"\\wsl$\Debian\home\my notes", script);
    assert_eq!(command.get_program(), "wsl.exe");
    assert!(command.get_args().eq([
        "--distribution",
        "Debian",
        "--cd",
        "/home/my notes",
        "--exec",
        "/bin/sh",
        "-c",
        script,
    ]));
}
