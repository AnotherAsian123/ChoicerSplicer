//! Runs an ffmpeg render plan and reports progress.

use crate::ffmpeg::{command, FfmpegInfo};
use crate::render::{parse_progress_line, RenderPlan};
use std::io::{BufRead, BufReader, Read};
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Debug, thiserror::Error)]
pub enum RunError {
    #[error("could not start ffmpeg: {0}")]
    Spawn(std::io::Error),
    #[error("could not write the temporary filter file: {0}")]
    Script(std::io::Error),
    #[error("ffmpeg failed: {0}")]
    Failed(String),
    #[error("cancelled")]
    Cancelled,
}

/// Writes the filter script, runs ffmpeg, and streams progress (0..1).
/// On failure or cancel the partial output file is removed.
pub fn execute(
    ff: &FfmpegInfo,
    plan: &RenderPlan,
    script_path: &Path,
    cancel: &AtomicBool,
    progress: &dyn Fn(f64),
) -> Result<(), RunError> {
    std::fs::write(script_path, &plan.filter_script).map_err(RunError::Script)?;
    let output = plan.args.last().cloned().unwrap_or_default();
    let mut child = command(&ff.ffmpeg)
        .args(&plan.args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(RunError::Spawn)?;
    let mut stderr = child.stderr.take().unwrap();
    let err_thread = std::thread::spawn(move || {
        let mut s = String::new();
        let _ = stderr.read_to_string(&mut s);
        s
    });
    let stdout = BufReader::new(child.stdout.take().unwrap());
    for line in stdout.lines().map_while(Result::ok) {
        if cancel.load(Ordering::Relaxed) {
            let _ = child.kill();
            let _ = child.wait();
            let _ = std::fs::remove_file(&output);
            let _ = std::fs::remove_file(script_path);
            return Err(RunError::Cancelled);
        }
        if let Some(t) = parse_progress_line(&line) {
            if plan.duration > 0.0 {
                progress((t / plan.duration).clamp(0.0, 1.0));
            }
        }
    }
    let status = child.wait().map_err(RunError::Spawn)?;
    let err = err_thread.join().unwrap_or_default();
    let _ = std::fs::remove_file(script_path);
    if !status.success() {
        let _ = std::fs::remove_file(&output);
        let msg = err
            .lines()
            .rfind(|l| !l.trim().is_empty())
            .unwrap_or("unknown error")
            .to_string();
        return Err(RunError::Failed(msg));
    }
    progress(1.0);
    Ok(())
}
