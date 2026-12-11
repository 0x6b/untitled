use std::{
    io::{Error, ErrorKind, Result, Write},
    process::{Command, Stdio},
    thread,
};

use helix_core::SmallVec;

use super::*;

fn run(mut shell: Command, input: Option<&str>) -> Result<String> {
    let child = shell
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn();
    #[cfg(windows)]
    let child =
        child.map_err(|e| Error::new(e.kind(), format!("Could not start WSL (wsl.exe): {e}")));
    let mut child = child?;
    let stdin = child.stdin.take();
    // Drain output while writing: either pipe can exceed the OS buffer.
    let output = thread::scope(|scope| -> Result<_> {
        let writer = scope.spawn(move || match (stdin, input) {
            (Some(mut stream), Some(s)) => stream.write_all(s.as_bytes()),
            _ => Ok(()),
        });
        let result = child.wait_with_output()?;
        if let Err(e) = writer.join().unwrap()
            && e.kind() != ErrorKind::BrokenPipe
        {
            return Err(e);
        }
        Ok(result)
    })?;
    if !output.status.success() {
        // WSL uses -1 for launcher errors and can print those diagnostics to stdout.
        #[cfg(windows)]
        if output.status.code() == Some(-1) {
            let diagnostic = if output.stdout.is_empty() { &output.stderr } else { &output.stdout };
            return Err(Error::other(format!(
                "Could not start WSL ({}): {}",
                output.status,
                String::from_utf8_lossy(diagnostic).trim()
            )));
        }
        let prefix = if cfg!(windows) { "WSL command failed: " } else { "" };
        return Err(Error::other(format!(
            "{prefix}{}: {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    String::from_utf8(output.stdout).map_err(Error::other)
}

impl Editor {
    pub fn shell_output(&mut self, insert: bool) -> Result<()> {
        if self.cmd.trim().is_empty() {
            return Ok(());
        }
        #[cfg(windows)]
        let dir = self.working_dir()?;
        let shell = || {
            #[cfg(windows)]
            let command = crate::wsl::shell_command(&dir.to_string_lossy(), &self.cmd);
            #[cfg(not(windows))]
            let command = {
                let mut command = Command::new("sh");
                command.args(["-c", &self.cmd]);
                command
            };
            command
        };
        let doc = self.buffer.document();
        let sel = self.buffer.selection(&doc);
        let mut changes = Vec::new();
        let mut ranges = SmallVec::new();
        let mut offset = 0isize;
        let shared = insert.then(|| run(shell(), None)).transpose()?;
        for r in &sel {
            let fragment = r.fragment(doc.slice(..));
            let mut output = match &shared {
                Some(s) => s.clone(),
                None => run(shell(), Some(&fragment))?,
            };
            if !fragment.ends_with('\n') && output.ends_with('\n') {
                output.pop();
                if output.ends_with('\r') {
                    output.pop();
                }
            }
            let start = r.from().saturating_add_signed(offset);
            let len = output.chars().count();
            ranges.push(Range::new(start, start + len).with_direction(r.direction()));
            let end = if insert { r.from() } else { r.to() };
            changes.push((r.from(), end, Some(output.into())));
            offset += len as isize - (end - r.from()) as isize;
        }
        let tx = Transaction::change(&doc, changes.into_iter())
            .with_selection(Selection::new(ranges, sel.primary_index()));
        self.apply(doc, sel, &tx, Placement::Transaction);
        Ok(())
    }
}
