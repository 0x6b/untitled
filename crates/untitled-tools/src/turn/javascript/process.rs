#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::{
    env::{current_exe, var_os},
    io::{self, BufRead, BufReader, Read, Write, stdin},
    process::{Command, Stdio},
    thread::{scope, sleep},
    time::{Duration, Instant},
};

use rquickjs::{CatchResultExt, Context, Runtime, function::Func};
use serde::{Deserialize, Serialize};
use serde_json::{from_str, to_string};

use super::{Input, Output, Sources, TIMEOUT, markdown::parse};

const WORKER: &str = "UNTITLED_ED_JS_WORKER";
const PIPE_LIMIT: u64 = 20 * 1024 * 1024;

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum WorkerMessage {
    Request(String),
    Error(String),
    #[serde(untagged, skip_serializing)]
    Finished(Output),
}

fn exchange(args: String) -> rquickjs::Result<String> {
    println!("{}", to_string(&WorkerMessage::Request(args)).unwrap());
    let mut answer = String::new();
    stdin().read_line(&mut answer)?;
    Ok(answer)
}

fn evaluate(input: String) -> Result<String, String> {
    let rt = Runtime::new().map_err(|e| e.to_string())?;
    rt.set_memory_limit(64 * 1024 * 1024);
    rt.set_max_stack_size(512 * 1024);
    let deadline = Instant::now() + TIMEOUT;
    rt.set_interrupt_handler(Some(Box::new(move || Instant::now() >= deadline)));
    let context = Context::full(&rt).map_err(|e| e.to_string())?;
    context.with(|ctx| {
        let globals = ctx.globals();
        globals.set("input", input).map_err(|e| e.to_string())?;
        globals
            .set("exchange", Func::from(exchange))
            .map_err(|e| e.to_string())?;
        globals
            .set("markdown", Func::from(|text: String| parse(&text)))
            .map_err(|e| e.to_string())?;
        ctx.eval::<String, _>(include_str!("api.js"))
            .catch(&ctx)
            .map_err(|e| e.to_string())
    })
}

/// Enter the one-shot interpreter before initializing the editor or opening its databases.
pub fn worker() -> io::Result<bool> {
    if var_os(WORKER).is_none() {
        return Ok(false);
    }
    let mut input = String::new();
    stdin().read_line(&mut input)?;
    match evaluate(input) {
        Ok(result) => println!("{result}"),
        Err(error) => {
            let message = WorkerMessage::Error(error.chars().take(512).collect());
            println!("{}", to_string(&message)?);
        }
    }
    Ok(true)
}

pub(super) fn execute(
    input: Input<'_>,
    sources: &mut Sources<'_>,
    deadline: Instant,
    running: impl Fn() -> bool,
) -> Result<Output, String> {
    let mut cmd = Command::new(current_exe().map_err(|e| e.to_string())?);
    #[cfg(test)]
    cmd.args(["--ignored", "--nocapture", "--exact", "turn::javascript::process::worker_entry"]);
    #[cfg(windows)]
    CommandExt::creation_flags(&mut cmd, 0x08000000);
    let mut child = cmd
        .env_clear()
        .env(WORKER, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| "Could not start JavaScript worker")?;
    let mut writer = child.stdin.take().unwrap();
    let reader = BufReader::new(child.stdout.take().unwrap().take(PIPE_LIMIT));
    // Keep the cancellation probe on the caller's thread. Killing the child
    // also releases a blocked pipe, even inside an uninterruptible JS builtin.
    scope(|scope| {
        let io = scope.spawn(move || -> Result<Output, String> {
            let failed = "JavaScript worker stopped or exceeded its output limit";
            writeln!(writer, "{}", to_string(&input).map_err(|_| failed)?).map_err(|_| failed)?;
            for line in reader.lines() {
                let line = line.map_err(|_| failed)?;
                #[cfg(test)]
                if !line.starts_with('{') {
                    continue;
                }
                let message = from_str(&line).map_err(|error| {
                    if error.is_data() {
                        "Invalid result or proposal; check reason and return JSON"
                    } else {
                        failed
                    }
                })?;
                match message {
                    WorkerMessage::Error(error) => return Err(error),
                    WorkerMessage::Request(request) => {
                        let args = from_str(&request).map_err(|_| "Invalid read")?;
                        let reply = sources.request(args, deadline)?;
                        writeln!(writer, "{reply}").map_err(|_| failed)?;
                    }
                    WorkerMessage::Finished(output) => return Ok(output),
                }
            }
            Err(failed.into())
        });
        while !io.is_finished() && Instant::now() < deadline && running() {
            sleep(Duration::from_millis(15));
        }
        let finished = io.is_finished();
        let _ = child.kill();
        let _ = child.wait();
        let result = io.join().map_err(|_| "Worker communication failed")?;
        if !finished || Instant::now() >= deadline {
            return Err("Stopped or timed out".into());
        }
        result
    })
}

#[cfg(test)]
#[test]
#[ignore = "Child process entry point"]
fn worker_entry() {
    worker().unwrap();
}
