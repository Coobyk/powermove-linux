//! curl-backed system networking for Linux. Redirects are followed one hop at
//! a time so reach policy is enforced before each next origin is contacted.
use super::{MAX_REDIRECTS, MEDIA_REDIRECTS, Reach, Slot, Streamed, admit, same_origin};
use pm_runtime_v8::{Error, FetchRequest, FetchResponse, Result};
use std::{
    io::{Read, Write},
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};

#[derive(Clone)]
pub struct Task {
    cancelled: Arc<AtomicBool>,
    pid: Arc<AtomicU32>,
}
impl Task {
    pub fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let pid = self.pid.load(Ordering::Acquire);
        if pid != 0 {
            unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        }
    }
}
struct Hop {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    location: Option<String>,
}
fn parse_head(head: &[u8]) -> Result<(u16, Vec<(String, String)>)> {
    let text =
        std::str::from_utf8(head).map_err(|_| Error::Host("invalid response headers".into()))?;
    let mut lines = text.split("\r\n");
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| Error::Host("invalid response status".into()))?;
    let mut headers = vec![];
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_owned(), value.trim().to_owned()));
        }
    }
    Ok((status, headers))
}
fn hop(
    input: &FetchRequest,
    url: &str,
    headers: &[(String, String)],
    task: &Task,
    chunks: Option<&std::sync::mpsc::Sender<Streamed>>,
) -> Result<Hop> {
    let remaining = input
        .deadline
        .saturating_duration_since(std::time::Instant::now());
    if remaining.is_zero() {
        return Err(Error::Host("Request timed out".into()));
    }
    let mut command = Command::new("curl");
    command
        .args([
            "--silent",
            "--show-error",
            "--no-buffer",
            "--http1.1",
            "--no-buffer",
            "--dump-header",
            "-",
        ])
        .arg("--max-time")
        .arg(remaining.as_secs().max(1).to_string())
        .arg("--request")
        .arg(&input.method)
        .arg("--url")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    for (name, value) in headers {
        command.arg("--header").arg(format!("{name}: {value}"));
    }
    let body_file = if input.body.is_empty() {
        None
    } else {
        let mut file = tempfile::NamedTempFile::new().map_err(|e| Error::Host(e.to_string()))?;
        file.write_all(&input.body)
            .map_err(|e| Error::Host(e.to_string()))?;
        command
            .arg("--data-binary")
            .arg(format!("@{}", file.path().display()));
        Some(file)
    };
    let mut child = command
        .spawn()
        .map_err(|e| Error::Host(format!("curl could not start: {e}")))?;
    task.pid.store(child.id(), Ordering::Release);
    let mut stdout = child.stdout.take().unwrap();
    let mut stderr = child.stderr.take().unwrap();
    let mut pending = Vec::new();
    let mut body = Vec::new();
    let mut received = 0usize;
    let mut head = None;
    let mut stream_body = false;
    let mut failure = None;
    let mut buf = [0u8; 8192];
    loop {
        if task.cancelled.load(Ordering::Acquire) {
            failure = Some(Error::Host("request cancelled".into()));
            break;
        }
        match stdout.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                pending.extend_from_slice(&buf[..n]);
                if head.is_none()
                    && let Some(end) = pending.windows(4).position(|w| w == b"\r\n\r\n")
                {
                    let raw = pending[..end + 4].to_vec();
                    pending.drain(..end + 4);
                    match parse_head(&raw) {
                        Ok(parsed) => {
                            let redirect = matches!(parsed.0, 301 | 302 | 303 | 307 | 308)
                                && parsed
                                    .1
                                    .iter()
                                    .any(|(name, _)| name.eq_ignore_ascii_case("location"));
                            stream_body = !redirect;
                            if !redirect && let Some(chunks) = chunks {
                                let _ = chunks.send(Streamed::Status(parsed.0));
                            }
                            let declared = parsed
                                .1
                                .iter()
                                .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
                                .and_then(|(_, v)| v.parse::<usize>().ok());
                            if declared.is_some_and(|len| len > input.max_response_bytes) {
                                failure = Some(Error::Quota("response bytes"));
                            }
                            head = Some(parsed);
                        }
                        Err(error) => failure = Some(error),
                    }
                }
                if head.is_some() && !pending.is_empty() {
                    if received.saturating_add(pending.len()) > input.max_response_bytes {
                        failure = Some(Error::Quota("response bytes"));
                    } else {
                        if let Some(chunks) = chunks {
                            if stream_body {
                                let _ = chunks.send(Streamed::Data(pending.clone()));
                            }
                        } else {
                            body.extend_from_slice(&pending);
                        }
                        received += pending.len();
                        pending.clear();
                    }
                }
                if failure.is_some() {
                    break;
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(error) => {
                failure = Some(Error::Host(error.to_string()));
                break;
            }
        }
    }
    if failure.is_some() {
        let _ = child.kill();
    }
    let exit = child.wait();
    let mut error_text = String::new();
    let _ = stderr.read_to_string(&mut error_text);
    task.pid.store(0, Ordering::Release);
    drop(body_file);
    if let Some(error) = failure {
        return Err(error);
    }
    match exit {
        Ok(exit) if exit.success() => {}
        Ok(exit) => {
            return Err(Error::Host(format!(
                "curl failed ({exit}): {}",
                error_text.trim()
            )));
        }
        Err(error) => return Err(Error::Host(error.to_string())),
    }
    let Some((status, headers)) = head else {
        return Err(Error::Host("the response had no HTTP headers".into()));
    };
    let location = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("location"))
        .map(|(_, value)| value.clone());
    Ok(Hop {
        status,
        headers,
        body,
        location,
    })
}
fn perform(
    input: FetchRequest,
    reach: Reach,
    result: Slot,
    chunks: Option<std::sync::mpsc::Sender<Streamed>>,
    task: Task,
) {
    let outcome = (|| {
        let mut request = input;
        let mut url = request.url.clone();
        let mut headers = request.headers.clone();
        let mut redirects = 0usize;
        loop {
            admit(&url, reach)?;
            let found = hop(&request, &url, &headers, &task, chunks.as_ref())?;
            let redirect = matches!(found.status, 301 | 302 | 303 | 307 | 308);
            let Some(location) = found.location.filter(|_| redirect) else {
                return Ok(FetchResponse {
                    status: found.status,
                    url,
                    headers: found.headers,
                    body: found.body,
                });
            };
            redirects += 1;
            let limit = if reach == Reach::Media {
                MEDIA_REDIRECTS
            } else {
                MAX_REDIRECTS
            };
            if redirects > limit {
                return Err(Error::Host("Too many redirects".into()));
            }
            let next = url::Url::parse(&url)
                .map_err(|_| Error::Invalid("request URL"))?
                .join(&location)
                .map_err(|_| Error::Invalid("redirect URL"))?
                .to_string();
            admit(&next, reach)?;
            if !same_origin(&url, &next) {
                headers.retain(|(name, _)| {
                    !matches!(
                        name.to_ascii_lowercase().as_str(),
                        "authorization" | "cookie" | "proxy-authorization"
                    )
                });
            }
            let rewrite_get = found.status == 303
                || (matches!(found.status, 301 | 302)
                    && request.method.eq_ignore_ascii_case("POST"));
            if rewrite_get {
                request.method = "GET".into();
                request.body.clear();
                headers.retain(|(name, _)| {
                    !matches!(
                        name.to_ascii_lowercase().as_str(),
                        "content-length" | "content-type"
                    )
                });
            }
            url = next;
        }
    })();
    *result.lock().unwrap() = Some(outcome);
}
pub fn start(
    input: &FetchRequest,
    reach: Reach,
    result: Slot,
    chunks: Option<std::sync::mpsc::Sender<Streamed>>,
) -> Result<Task> {
    let task = Task {
        cancelled: Arc::new(AtomicBool::new(false)),
        pid: Arc::new(AtomicU32::new(0)),
    };
    let request = FetchRequest {
        url: input.url.clone(),
        method: input.method.clone(),
        headers: input.headers.clone(),
        body: input.body.clone(),
        max_response_bytes: input.max_response_bytes,
        deadline: input.deadline,
    };
    let worker = task.clone();
    std::thread::spawn(move || perform(request, reach, result, chunks, worker));
    Ok(task)
}
