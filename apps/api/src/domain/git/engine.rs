use crate::common::error::AppError;
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use uuid::Uuid;

pub const MAX_BLOB_BYTES: usize = 1024 * 1024; // 1 MiB inline viewer cap
pub const MAX_DIFF_BYTES: usize = 512 * 1024; // 512 KiB diff cap

#[derive(Debug, Clone, Serialize)]
pub struct GitBranch {
    pub name: String,
    pub oid: String,
    pub is_default: bool,
    pub committed_at: String,
    pub subject: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitTag {
    pub name: String,
    pub oid: String,
    pub created_at: String,
    pub subject: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitTreeEntry {
    pub name: String,
    pub path: String,
    pub kind: String, // "tree" or "blob"
    pub mode: String,
    pub oid: String,
    pub size: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitBlobResponse {
    pub path: String,
    pub git_ref: String,
    pub size: u64,
    pub is_binary: bool,
    pub truncated: bool,
    pub content: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitCommitSummary {
    pub oid: String,
    pub short_oid: String,
    pub author_name: String,
    pub author_email: String,
    pub authored_at: String,
    pub subject: String,
    pub signature_status: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitDiffFile {
    pub path: String,
    pub status: String,
    pub additions: u32,
    pub deletions: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitDiffSummary {
    pub base_oid: String,
    pub head_oid: String,
    pub files: Vec<GitDiffFile>,
    pub diff: String,
    pub diff_truncated: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct GitCommitDetail {
    pub oid: String,
    pub short_oid: String,
    pub author_name: String,
    pub author_email: String,
    pub authored_at: String,
    pub subject: String,
    pub body: String,
    pub diff: String,
    pub diff_truncated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceivePackUpdate {
    pub old_oid: String,
    pub new_oid: String,
    pub ref_name: String,
}

pub fn repos_root() -> PathBuf {
    let raw = std::env::var("GIT_REPOS_PATH").unwrap_or_else(|_| "repos".into());
    let path = PathBuf::from(raw);
    if path.is_relative() {
        if let Ok(cwd) = std::env::current_dir() {
            return cwd.join(path);
        }
    }
    path
}

pub fn repo_disk_path(workspace_id: Uuid, repo_id: Uuid) -> PathBuf {
    repos_root()
        .join(workspace_id.to_string())
        .join(format!("{repo_id}.git"))
}

pub fn normalize_slug(input: &str) -> Result<String, AppError> {
    let trimmed = input.trim().to_ascii_lowercase();
    let stripped = trimmed.strip_suffix(".git").unwrap_or(&trimmed);
    if stripped.is_empty() || stripped.len() > 100 {
        return Err(AppError::ValidationError(
            "Repository slug must be 1 to 100 characters".into(),
        ));
    }
    if stripped == "."
        || stripped == ".."
        || stripped.starts_with('-')
        || stripped.starts_with('.')
        || stripped.ends_with('.')
        || stripped.contains("..")
    {
        return Err(AppError::ValidationError(
            "Repository slug contains invalid characters".into(),
        ));
    }
    if !stripped
        .bytes()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err(AppError::ValidationError(
            "Repository slug may only contain lowercase letters, numbers, '-', '_', and '.'".into(),
        ));
    }
    Ok(stripped.to_string())
}

pub fn validate_git_ref(git_ref: &str) -> Result<(), AppError> {
    if git_ref.is_empty() || git_ref.len() > 120 {
        return Err(AppError::BadRequest(
            "Git ref must be 1 to 120 characters".into(),
        ));
    }
    if git_ref.starts_with('-')
        || git_ref.starts_with('/')
        || git_ref.ends_with('/')
        || git_ref.ends_with('.')
        || git_ref.contains("..")
        || git_ref.contains("@{")
        || git_ref.contains("//")
    {
        return Err(AppError::BadRequest("Invalid git ref".into()));
    }
    if git_ref.chars().any(|c| {
        c.is_control() || c.is_whitespace() || matches!(c, '~' | '^' | ':' | '?' | '*' | '[' | '\\')
    }) {
        return Err(AppError::BadRequest(
            "Git ref contains disallowed characters".into(),
        ));
    }
    Ok(())
}

pub fn validate_repo_path(path: &str) -> Result<String, AppError> {
    let normalized = path.trim().trim_matches('/').to_string();
    if normalized.len() > 500 {
        return Err(AppError::BadRequest("Path is too long".into()));
    }
    if normalized.is_empty() {
        return Ok(normalized);
    }
    if normalized.contains('\\') || normalized.chars().any(|c| c.is_control()) {
        return Err(AppError::BadRequest(
            "Path contains invalid characters".into(),
        ));
    }
    for segment in normalized.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(AppError::BadRequest("Invalid repository path".into()));
        }
    }
    Ok(normalized)
}

pub fn validate_oid(oid: &str) -> Result<(), AppError> {
    if !(4..=64).contains(&oid.len()) || !oid.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(AppError::BadRequest("Invalid commit hash".into()));
    }
    Ok(())
}

fn git_cmd(repo_path: &Path) -> Command {
    let mut cmd = Command::new("git");
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("--git-dir")
        .arg(repo_path);
    cmd
}

async fn run_git_with_stdin(
    repo_path: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    input: &[u8],
) -> Result<Vec<u8>, AppError> {
    let mut cmd = git_cmd(repo_path);
    cmd.args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in envs {
        cmd.env(k, v);
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| AppError::Internal(format!("Failed to start git: {e}")))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input)
            .await
            .map_err(|e| AppError::Internal(format!("Failed to write git stdin: {e}")))?;
        let _ = stdin.shutdown().await;
    }
    let output = child
        .wait_with_output()
        .await
        .map_err(|e| AppError::Internal(format!("Failed waiting for git: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::Internal(format!(
            "git {} failed: {}",
            args.first().copied().unwrap_or("command"),
            stderr.trim()
        )));
    }
    Ok(output.stdout)
}

pub async fn init_bare_repo(
    repo_path: &Path,
    default_branch: &str,
    init_readme: Option<(&str, &str, &str, &str)>,
) -> Result<(), AppError> {
    validate_git_ref(default_branch)?;
    if let Some(parent) = repo_path.parent() {
        tokio::fs::create_dir_all(parent)
            .await
            .map_err(|e| AppError::Internal(format!("Could not create repo directory: {e}")))?;
    }

    let init_out = Command::new("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("init")
        .arg("--bare")
        .arg(repo_path)
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to run git init: {e}")))?;
    if !init_out.status.success() {
        return Err(AppError::Internal(format!(
            "git init failed: {}",
            String::from_utf8_lossy(&init_out.stderr).trim()
        )));
    }

    let head_ref = format!("refs/heads/{default_branch}");
    let sym = git_cmd(repo_path)
        .args(["symbolic-ref", "HEAD", &head_ref])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("Failed to set default branch: {e}")))?;
    if !sym.status.success() {
        return Err(AppError::Internal(format!(
            "git symbolic-ref failed: {}",
            String::from_utf8_lossy(&sym.stderr).trim()
        )));
    }

    let _ = git_cmd(repo_path)
        .args(["config", "http.receivepack", "true"])
        .output()
        .await;

    if let Some((repo_name, description, author_name, author_email)) = init_readme {
        let readme = if description.trim().is_empty() {
            format!("# {repo_name}\n\nHosted on Kanbrix.\n")
        } else {
            format!("# {repo_name}\n\n{}\n", description.trim())
        };
        let blob_bytes = run_git_with_stdin(
            repo_path,
            &["hash-object", "-w", "--stdin"],
            &[],
            readme.as_bytes(),
        )
        .await?;
        let blob_oid = String::from_utf8_lossy(&blob_bytes).trim().to_string();

        let tree_input = format!("100644 blob {blob_oid}\tREADME.md\n");
        let tree_bytes =
            run_git_with_stdin(repo_path, &["mktree"], &[], tree_input.as_bytes()).await?;
        let tree_oid = String::from_utf8_lossy(&tree_bytes).trim().to_string();

        let safe_name = if author_name.trim().is_empty() {
            "Kanbrix"
        } else {
            author_name.trim()
        };
        let safe_email = if author_email.trim().is_empty() {
            "noreply@kanbrix.local"
        } else {
            author_email.trim()
        };
        let commit_bytes = run_git_with_stdin(
            repo_path,
            &["commit-tree", &tree_oid],
            &[
                ("GIT_AUTHOR_NAME", safe_name),
                ("GIT_AUTHOR_EMAIL", safe_email),
                ("GIT_COMMITTER_NAME", safe_name),
                ("GIT_COMMITTER_EMAIL", safe_email),
            ],
            b"Initial commit\n",
        )
        .await?;
        let commit_oid = String::from_utf8_lossy(&commit_bytes).trim().to_string();

        let upd = git_cmd(repo_path)
            .args(["update-ref", &head_ref, &commit_oid])
            .output()
            .await
            .map_err(|e| AppError::Internal(format!("Failed to update ref: {e}")))?;
        if !upd.status.success() {
            return Err(AppError::Internal(format!(
                "git update-ref failed: {}",
                String::from_utf8_lossy(&upd.stderr).trim()
            )));
        }
    }

    Ok(())
}

pub async fn delete_bare_repo(repo_path: &Path) {
    let _ = tokio::fs::remove_dir_all(repo_path).await;
}

pub async fn compute_dir_size_bytes(repo_path: PathBuf) -> i64 {
    tokio::task::spawn_blocking(move || {
        fn walk(dir: &Path) -> u64 {
            let mut total = 0u64;
            let Ok(entries) = std::fs::read_dir(dir) else {
                return 0;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                if let Ok(meta) = entry.metadata() {
                    if meta.is_dir() {
                        total = total.saturating_add(walk(&path));
                    } else if meta.is_file() {
                        total = total.saturating_add(meta.len());
                    }
                }
            }
            total
        }
        walk(&repo_path).min(i64::MAX as u64) as i64
    })
    .await
    .unwrap_or(0)
}

pub async fn list_branches(
    repo_path: &Path,
    default_branch: &str,
) -> Result<Vec<GitBranch>, AppError> {
    if !tokio::fs::try_exists(repo_path).await.unwrap_or(false) {
        return Ok(vec![]);
    }
    let output = git_cmd(repo_path)
        .args([
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:short)%00%(objectname)%00%(committerdate:iso-strict)%00%(subject)",
            "refs/heads",
        ])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git for-each-ref failed: {e}")))?;

    if !output.status.success() {
        return Ok(vec![]);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut branches = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(4, '\0');
        let name = parts.next().unwrap_or_default().to_string();
        let oid = parts.next().unwrap_or_default().to_string();
        let committed_at = parts.next().unwrap_or_default().to_string();
        let subject = parts.next().unwrap_or_default().to_string();
        if !name.is_empty() {
            branches.push(GitBranch {
                is_default: name == default_branch,
                name,
                oid,
                committed_at,
                subject,
            });
        }
    }
    Ok(branches)
}

pub async fn list_tags(repo_path: &Path) -> Result<Vec<GitTag>, AppError> {
    if !tokio::fs::try_exists(repo_path).await.unwrap_or(false) {
        return Ok(vec![]);
    }
    let output = git_cmd(repo_path)
        .args([
            "for-each-ref",
            "--sort=-creatordate",
            "--format=%(refname:short)%00%(objectname)%00%(creatordate:iso-strict)%00%(subject)",
            "refs/tags",
        ])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git for-each-ref tags failed: {e}")))?;

    if !output.status.success() {
        return Ok(vec![]);
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let mut tags = Vec::new();
    for line in text.lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(4, '\0');
        let name = parts.next().unwrap_or_default().to_string();
        let oid = parts.next().unwrap_or_default().to_string();
        let created_at = parts.next().unwrap_or_default().to_string();
        let subject = parts.next().unwrap_or_default().to_string();
        if !name.is_empty() {
            tags.push(GitTag {
                name,
                oid,
                created_at,
                subject,
            });
        }
    }
    Ok(tags)
}

pub async fn list_tree(
    repo_path: &Path,
    git_ref: &str,
    subpath: &str,
) -> Result<Vec<GitTreeEntry>, AppError> {
    validate_git_ref(git_ref)?;
    let clean_path = validate_repo_path(subpath)?;
    if !tokio::fs::try_exists(repo_path).await.unwrap_or(false) {
        return Ok(vec![]);
    }
    let spec = if clean_path.is_empty() {
        git_ref.to_string()
    } else {
        format!("{git_ref}:{clean_path}")
    };
    let output = git_cmd(repo_path)
        .args(["ls-tree", "-l", &spec])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git ls-tree failed: {e}")))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        if stderr.contains("Not a valid object name") || stderr.contains("does not exist") {
            return Ok(vec![]);
        }
        return Err(AppError::NotFound(format!(
            "Path or ref not found: {}",
            stderr.trim()
        )));
    }

    let text = String::from_utf8_lossy(&output.stdout);
    let mut entries = Vec::new();
    for line in text.lines() {
        let Some((meta, name)) = line.split_once('\t') else {
            continue;
        };
        let mut cols = meta.split_whitespace();
        let mode = cols.next().unwrap_or_default().to_string();
        let kind = cols.next().unwrap_or_default().to_string();
        let oid = cols.next().unwrap_or_default().to_string();
        let size_raw = cols.next().unwrap_or("-");
        let size = size_raw.parse::<u64>().ok();
        let entry_path = if clean_path.is_empty() {
            name.to_string()
        } else {
            format!("{clean_path}/{name}")
        };
        entries.push(GitTreeEntry {
            name: name.to_string(),
            path: entry_path,
            kind,
            mode,
            oid,
            size,
        });
    }

    entries.sort_by(|a, b| {
        let a_dir = a.kind == "tree";
        let b_dir = b.kind == "tree";
        b_dir
            .cmp(&a_dir)
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });

    Ok(entries)
}

pub async fn read_blob(
    repo_path: &Path,
    git_ref: &str,
    file_path: &str,
) -> Result<GitBlobResponse, AppError> {
    validate_git_ref(git_ref)?;
    let clean_path = validate_repo_path(file_path)?;
    if clean_path.is_empty() {
        return Err(AppError::BadRequest("File path is required".into()));
    }
    let spec = format!("{git_ref}:{clean_path}");
    let size_out = git_cmd(repo_path)
        .args(["cat-file", "-s", &spec])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git cat-file -s failed: {e}")))?;
    if !size_out.status.success() {
        return Err(AppError::NotFound("File not found in repository".into()));
    }
    let size = String::from_utf8_lossy(&size_out.stdout)
        .trim()
        .parse::<u64>()
        .unwrap_or(0);

    if size as usize > MAX_BLOB_BYTES {
        return Ok(GitBlobResponse {
            path: clean_path,
            git_ref: git_ref.to_string(),
            size,
            is_binary: true,
            truncated: true,
            content: None,
        });
    }

    let data_out = git_cmd(repo_path)
        .args(["cat-file", "-p", &spec])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git cat-file -p failed: {e}")))?;
    if !data_out.status.success() {
        return Err(AppError::NotFound("File not found in repository".into()));
    }

    let bytes = data_out.stdout;
    if bytes.contains(&0) {
        return Ok(GitBlobResponse {
            path: clean_path,
            git_ref: git_ref.to_string(),
            size,
            is_binary: true,
            truncated: false,
            content: None,
        });
    }

    match String::from_utf8(bytes) {
        Ok(text) => Ok(GitBlobResponse {
            path: clean_path,
            git_ref: git_ref.to_string(),
            size,
            is_binary: false,
            truncated: false,
            content: Some(text),
        }),
        Err(_) => Ok(GitBlobResponse {
            path: clean_path,
            git_ref: git_ref.to_string(),
            size,
            is_binary: true,
            truncated: false,
            content: None,
        }),
    }
}

pub async fn list_commits(
    repo_path: &Path,
    git_ref: &str,
    subpath: &str,
    limit: usize,
) -> Result<Vec<GitCommitSummary>, AppError> {
    validate_git_ref(git_ref)?;
    let clean_path = validate_repo_path(subpath)?;
    if !tokio::fs::try_exists(repo_path).await.unwrap_or(false) {
        return Ok(vec![]);
    }
    let safe_limit = limit.clamp(1, 100).to_string();
    let mut cmd = git_cmd(repo_path);
    cmd.args([
        "log",
        "-n",
        &safe_limit,
        "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%s%x1f%G?%x1e",
        git_ref,
        "--",
    ]);
    if !clean_path.is_empty() {
        cmd.arg(&clean_path);
    }
    let output = cmd
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git log failed: {e}")))?;

    if !output.status.success() {
        return Ok(vec![]);
    }

    Ok(parse_commit_log(&String::from_utf8_lossy(&output.stdout)))
}

fn map_signature_code(code: &str) -> String {
    match code.trim() {
        "G" | "U" => "verified".to_string(),
        "B" | "X" | "Y" | "E" | "R" => "invalid".to_string(),
        _ => "unsigned".to_string(),
    }
}

fn parse_commit_log(text: &str) -> Vec<GitCommitSummary> {
    let mut commits = Vec::new();
    for record in text.split('\x1e') {
        let trimmed = record.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut fields = trimmed.split('\x1f');
        let oid = fields.next().unwrap_or_default().to_string();
        let short_oid = fields.next().unwrap_or_default().to_string();
        let author_name = fields.next().unwrap_or_default().to_string();
        let author_email = fields.next().unwrap_or_default().to_string();
        let authored_at = fields.next().unwrap_or_default().to_string();
        let subject = fields.next().unwrap_or_default().to_string();
        let sig_raw = fields.next().unwrap_or("N");
        if !oid.is_empty() {
            commits.push(GitCommitSummary {
                oid,
                short_oid,
                author_name,
                author_email,
                authored_at,
                subject,
                signature_status: map_signature_code(sig_raw),
            });
        }
    }
    commits
}

pub async fn read_commit_detail(repo_path: &Path, oid: &str) -> Result<GitCommitDetail, AppError> {
    validate_oid(oid)?;
    let output = git_cmd(repo_path)
        .args([
            "show",
            "--stat",
            "--patch",
            "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%s%x1f%b%x1e",
            oid,
        ])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git show failed: {e}")))?;

    if !output.status.success() {
        return Err(AppError::NotFound("Commit not found".into()));
    }

    let full = String::from_utf8_lossy(&output.stdout);
    let (header, raw_diff) = full.split_once('\x1e').unwrap_or((&full, ""));
    let mut fields = header.split('\x1f');
    let full_oid = fields.next().unwrap_or_default().trim().to_string();
    let short_oid = fields.next().unwrap_or_default().trim().to_string();
    let author_name = fields.next().unwrap_or_default().trim().to_string();
    let author_email = fields.next().unwrap_or_default().trim().to_string();
    let authored_at = fields.next().unwrap_or_default().trim().to_string();
    let subject = fields.next().unwrap_or_default().trim().to_string();
    let body = fields.next().unwrap_or_default().trim().to_string();

    let diff_trimmed = raw_diff.trim_start_matches('\n');
    let (diff, diff_truncated) = if diff_trimmed.len() > MAX_DIFF_BYTES {
        let mut end = MAX_DIFF_BYTES;
        while !diff_trimmed.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        (diff_trimmed[..end].to_string(), true)
    } else {
        (diff_trimmed.to_string(), false)
    };

    Ok(GitCommitDetail {
        oid: full_oid,
        short_oid,
        author_name,
        author_email,
        authored_at,
        subject,
        body,
        diff,
        diff_truncated,
    })
}

pub async fn archive_tar_gz(
    repo_path: &Path,
    git_ref: &str,
    prefix: &str,
) -> Result<Vec<u8>, AppError> {
    validate_git_ref(git_ref)?;
    let safe_prefix = prefix.trim_matches('/');
    let prefix_arg = format!("--prefix={safe_prefix}/");
    let output = git_cmd(repo_path)
        .args(["archive", "--format=tar.gz", &prefix_arg, git_ref])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git archive failed: {e}")))?;

    if !output.status.success() {
        return Err(AppError::NotFound(
            "Unable to archive requested ref (repository may be empty)".into(),
        ));
    }
    Ok(output.stdout)
}

fn smart_service_subcommand(service: &str) -> Result<&'static str, AppError> {
    match service {
        "git-upload-pack" => Ok("upload-pack"),
        "git-receive-pack" => Ok("receive-pack"),
        _ => Err(AppError::BadRequest("Unsupported git service".into())),
    }
}

pub async fn smart_http_info_refs(repo_path: &Path, service: &str) -> Result<Vec<u8>, AppError> {
    let subcmd = smart_service_subcommand(service)?;
    let output = Command::new("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([subcmd, "--stateless-rpc", "--advertise-refs"])
        .arg(repo_path)
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git {subcmd} failed: {e}")))?;

    if !output.status.success() {
        return Err(AppError::Internal(format!(
            "git {subcmd} advertise-refs failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    let line = format!("# service={service}\n");
    let header = format!("{:04x}{line}0000", line.len() + 4);
    let mut payload = Vec::with_capacity(header.len() + output.stdout.len());
    payload.extend_from_slice(header.as_bytes());
    payload.extend_from_slice(&output.stdout);
    Ok(payload)
}

pub async fn smart_http_rpc(
    repo_path: &Path,
    service: &str,
    body: &[u8],
) -> Result<Vec<u8>, AppError> {
    let subcmd = smart_service_subcommand(service)?;
    let mut child = Command::new("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args([subcmd, "--stateless-rpc"])
        .arg(repo_path)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| AppError::Internal(format!("Failed to start git {subcmd}: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(body)
            .await
            .map_err(|e| AppError::Internal(format!("Failed writing git rpc body: {e}")))?;
        let _ = stdin.shutdown().await;
    }

    let output = child
        .wait_with_output()
        .await
        .map_err(|e| AppError::Internal(format!("git {subcmd} wait failed: {e}")))?;

    if !output.status.success() {
        return Err(AppError::Internal(format!(
            "git {subcmd} rpc failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    Ok(output.stdout)
}

/// Parses pkt-line ref update commands from the beginning of a `git-receive-pack` request body.
pub fn parse_receive_pack_updates(body: &[u8]) -> Vec<ReceivePackUpdate> {
    let mut updates = Vec::new();
    let mut pos = 0usize;
    while pos + 4 <= body.len() {
        let Ok(len_str) = std::str::from_utf8(&body[pos..pos + 4]) else {
            break;
        };
        let Ok(pkt_len) = usize::from_str_radix(len_str, 16) else {
            break;
        };
        if pkt_len == 0 {
            break; // flush-pkt marks end of ref commands and start of packfile
        }
        if pkt_len < 4 || pos + pkt_len > body.len() {
            break;
        }
        let payload = &body[pos + 4..pos + pkt_len];
        pos += pkt_len;
        let cmd_bytes = payload.split(|&b| b == 0).next().unwrap_or(payload);
        let Ok(line) = std::str::from_utf8(cmd_bytes) else {
            continue;
        };
        let mut parts = line.split_whitespace();
        if let (Some(old_oid), Some(new_oid), Some(ref_name)) =
            (parts.next(), parts.next(), parts.next())
        {
            updates.push(ReceivePackUpdate {
                old_oid: old_oid.to_string(),
                new_oid: new_oid.to_string(),
                ref_name: ref_name.to_string(),
            });
        }
    }
    updates
}

pub fn branch_matches_pattern(branch: &str, pattern: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return branch.starts_with(prefix);
    }
    branch == pattern
}

pub async fn resolve_ref_oid(repo_path: &Path, git_ref: &str) -> Result<String, AppError> {
    validate_git_ref(git_ref)?;
    let out = git_cmd(repo_path)
        .args(["rev-parse", "--verify", git_ref])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git rev-parse failed: {e}")))?;
    if !out.status.success() {
        return Err(AppError::NotFound(format!(
            "Branch or ref '{git_ref}' not found"
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

pub async fn commits_between(
    repo_path: &Path,
    base_ref: &str,
    head_ref: &str,
    limit: usize,
) -> Result<Vec<GitCommitSummary>, AppError> {
    validate_git_ref(base_ref)?;
    validate_git_ref(head_ref)?;
    let safe_limit = limit.clamp(1, 100).to_string();
    let range = format!("{base_ref}..{head_ref}");
    let out = git_cmd(repo_path)
        .args([
            "log",
            "-n",
            &safe_limit,
            "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%s%x1f%G?%x1e",
            &range,
        ])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git log range failed: {e}")))?;
    if !out.status.success() {
        return Ok(vec![]);
    }
    Ok(parse_commit_log(&String::from_utf8_lossy(&out.stdout)))
}

pub async fn diff_refs(
    repo_path: &Path,
    base_ref: &str,
    head_ref: &str,
) -> Result<GitDiffSummary, AppError> {
    let base_oid = resolve_ref_oid(repo_path, base_ref).await?;
    let head_oid = resolve_ref_oid(repo_path, head_ref).await?;
    let range = format!("{base_oid}...{head_oid}");

    let numstat = git_cmd(repo_path)
        .args(["diff", "--numstat", &range])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git diff --numstat failed: {e}")))?;

    let mut files = Vec::new();
    if numstat.status.success() {
        let text = String::from_utf8_lossy(&numstat.stdout);
        for line in text.lines() {
            let mut cols = line.split('\t');
            let adds = cols.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
            let dels = cols.next().and_then(|v| v.parse::<u32>().ok()).unwrap_or(0);
            if let Some(path) = cols.next() {
                let status = if adds > 0 && dels == 0 {
                    "added"
                } else if adds == 0 && dels > 0 {
                    "deleted"
                } else {
                    "modified"
                };
                files.push(GitDiffFile {
                    path: path.to_string(),
                    status: status.to_string(),
                    additions: adds,
                    deletions: dels,
                });
            }
        }
    }

    let patch_out = git_cmd(repo_path)
        .args(["diff", "--patch", &range])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git diff --patch failed: {e}")))?;
    let full_diff = String::from_utf8_lossy(&patch_out.stdout);
    let (diff, diff_truncated) = if full_diff.len() > MAX_DIFF_BYTES {
        let mut end = MAX_DIFF_BYTES;
        while !full_diff.is_char_boundary(end) && end > 0 {
            end -= 1;
        }
        (full_diff[..end].to_string(), true)
    } else {
        (full_diff.to_string(), false)
    };

    Ok(GitDiffSummary {
        base_oid,
        head_oid,
        files,
        diff,
        diff_truncated,
    })
}

#[allow(clippy::too_many_arguments)]
pub async fn merge_branches(
    repo_path: &Path,
    source_branch: &str,
    target_branch: &str,
    strategy: &str,
    message: &str,
    author_name: &str,
    author_email: &str,
) -> Result<String, AppError> {
    validate_git_ref(source_branch)?;
    validate_git_ref(target_branch)?;
    if !matches!(strategy, "merge" | "squash" | "rebase") {
        return Err(AppError::ValidationError(
            "Merge strategy must be 'merge', 'squash', or 'rebase'".into(),
        ));
    }

    let work_dir = std::env::temp_dir().join(format!("kanbrix-merge-{}", Uuid::new_v4()));
    let result = merge_in_temp_clone(
        repo_path,
        &work_dir,
        source_branch,
        target_branch,
        strategy,
        message,
        author_name,
        author_email,
    )
    .await;
    let _ = tokio::fs::remove_dir_all(&work_dir).await;
    result
}

#[allow(clippy::too_many_arguments)]
async fn merge_in_temp_clone(
    repo_path: &Path,
    work_dir: &Path,
    source_branch: &str,
    target_branch: &str,
    strategy: &str,
    message: &str,
    author_name: &str,
    author_email: &str,
) -> Result<String, AppError> {
    let clone_out = Command::new("git")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .args(["clone", "--branch", target_branch])
        .arg(repo_path)
        .arg(work_dir)
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git clone for merge failed: {e}")))?;
    if !clone_out.status.success() {
        return Err(AppError::Conflict(format!(
            "Could not checkout target branch '{target_branch}': {}",
            String::from_utf8_lossy(&clone_out.stderr).trim()
        )));
    }

    let safe_name = if author_name.trim().is_empty() {
        "Kanbrix"
    } else {
        author_name.trim()
    };
    let safe_email = if author_email.trim().is_empty() {
        "noreply@kanbrix.local"
    } else {
        author_email.trim()
    };

    let run_work = |args: &[&str]| {
        let mut cmd = Command::new("git");
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", safe_name)
            .env("GIT_AUTHOR_EMAIL", safe_email)
            .env("GIT_COMMITTER_NAME", safe_name)
            .env("GIT_COMMITTER_EMAIL", safe_email)
            .arg("-C")
            .arg(work_dir)
            .args(args);
        cmd
    };

    let source_remote = format!("origin/{source_branch}");
    match strategy {
        "squash" => {
            let sq = run_work(&["merge", "--squash", &source_remote])
                .output()
                .await
                .map_err(|e| AppError::Internal(format!("git merge --squash failed: {e}")))?;
            if !sq.status.success() {
                return Err(AppError::Conflict(
                    "Merge conflict detected — resolve conflicts locally and push".into(),
                ));
            }
            let cm = run_work(&["commit", "-m", message])
                .output()
                .await
                .map_err(|e| AppError::Internal(format!("git commit failed: {e}")))?;
            if !cm.status.success() {
                return Err(AppError::Conflict(format!(
                    "Nothing to commit or merge failed: {}",
                    String::from_utf8_lossy(&cm.stderr).trim()
                )));
            }
        }
        "rebase" => {
            let rb = run_work(&["rebase", target_branch, &source_remote])
                .output()
                .await
                .map_err(|e| AppError::Internal(format!("git rebase failed: {e}")))?;
            if !rb.status.success() {
                return Err(AppError::Conflict(
                    "Rebase conflict detected — resolve conflicts locally and push".into(),
                ));
            }
            let ff = run_work(&["checkout", "-B", target_branch])
                .output()
                .await
                .map_err(|e| AppError::Internal(format!("git checkout failed: {e}")))?;
            if !ff.status.success() {
                return Err(AppError::Internal("Could not update rebased branch".into()));
            }
        }
        _ => {
            let mg = run_work(&["merge", "--no-ff", "-m", message, &source_remote])
                .output()
                .await
                .map_err(|e| AppError::Internal(format!("git merge failed: {e}")))?;
            if !mg.status.success() {
                return Err(AppError::Conflict(
                    "Merge conflict detected — resolve conflicts locally and push".into(),
                ));
            }
        }
    }

    let push = run_work(&["push", "origin", target_branch])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git push failed: {e}")))?;
    if !push.status.success() {
        return Err(AppError::Conflict(format!(
            "Failed to push merged commit: {}",
            String::from_utf8_lossy(&push.stderr).trim()
        )));
    }

    let sha_out = run_work(&["rev-parse", "HEAD"])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git rev-parse HEAD failed: {e}")))?;
    Ok(String::from_utf8_lossy(&sha_out.stdout).trim().to_string())
}

/// Seeds a bare Git repository with realistic files, a `v1.4.0` tag, and a `feature/oauth-pkce`
/// branch so Code Browser, diffs, tags, archives, and Pull Requests work immediately.
pub async fn seed_demo_bare_repo(
    repo_path: &Path,
    project_key: &str,
    repo_name: &str,
    author_name: &str,
    author_email: &str,
) -> Result<(String, String), AppError> {
    init_bare_repo(repo_path, "main", None).await?;

    let abs_repo_path = tokio::fs::canonicalize(repo_path)
        .await
        .unwrap_or_else(|_| repo_path.to_path_buf());
    let work_dir = std::env::temp_dir().join(format!("kanbrix-seed-{}", Uuid::new_v4()));
    let res = seed_demo_in_temp_clone(
        &abs_repo_path,
        &work_dir,
        project_key,
        repo_name,
        author_name,
        author_email,
    )
    .await;
    let _ = tokio::fs::remove_dir_all(&work_dir).await;
    res
}

async fn seed_demo_in_temp_clone(
    repo_path: &Path,
    work_dir: &Path,
    project_key: &str,
    repo_name: &str,
    author_name: &str,
    author_email: &str,
) -> Result<(String, String), AppError> {
    tokio::fs::create_dir_all(work_dir.join("src"))
        .await
        .map_err(|e| AppError::Internal(format!("Could not create seed workdir: {e}")))?;
    tokio::fs::create_dir_all(work_dir.join(".kanbrix").join("workflows"))
        .await
        .map_err(|e| AppError::Internal(format!("Could not create workflow dir: {e}")))?;

    let safe_name = if author_name.trim().is_empty() {
        "Kanbrix"
    } else {
        author_name.trim()
    };
    let safe_email = if author_email.trim().is_empty() {
        "noreply@kanbrix.local"
    } else {
        author_email.trim()
    };

    let run_git = |args: &[&str]| {
        let mut cmd = Command::new("git");
        cmd.env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", safe_name)
            .env("GIT_AUTHOR_EMAIL", safe_email)
            .env("GIT_COMMITTER_NAME", safe_name)
            .env("GIT_COMMITTER_EMAIL", safe_email)
            .arg("-C")
            .arg(work_dir)
            .args(args);
        cmd
    };

    run_git(&["init", "-b", "main"])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("git init seed failed: {e}")))?;

    let readme = format!(
        "# {repo_name}\n\nFull-stack Kanbrix v1.4.0 Forge+ sample repository for project `{project_key}`.\n\n## Included Showcase\n- Self-hosted Git Smart HTTP & branch protection\n- Pull Request `#1` (`feature/oauth-pkce` -> `main`) with inline comments & AI Code Review\n- Kanbrix Actions workflow (`.kanbrix/workflows/ci.yml`)\n- Package & OCI Container Registry artifacts (`v1.4.0`)\n- Tiered native Rust in-memory + Redis cache, MariaDB bridge, and zero-npm WASM UI ready\n- ForgeFed / ActivityPub federation actor\n"
    );
    let main_rs = r#"fn main() {
    println!("Kanbrix Forge+ sample service listening on :8080");
}

pub fn health_status() -> &'static str {
    "ok"
}
"#;
    let dockerfile = r#"FROM rust:1.94-alpine AS builder
WORKDIR /app
COPY . .
RUN cargo build --release

FROM alpine:3.24
COPY --from=builder /app/target/release/service /usr/local/bin/service
EXPOSE 8080
CMD ["service"]
"#;
    let workflow_yml = r#"name: CI Pipeline
on:
  push:
    branches: [main]
  pull_request:
    branches: [main]

jobs:
  build-and-test:
    runs-on: [linux, docker]
    steps:
      - name: Checkout repository
        run: git status
      - name: Run unit tests
        run: cargo test --locked
"#;

    tokio::fs::write(work_dir.join("README.md"), readme)
        .await
        .map_err(|e| AppError::Internal(format!("seed write README failed: {e}")))?;
    tokio::fs::write(work_dir.join("src").join("main.rs"), main_rs)
        .await
        .map_err(|e| AppError::Internal(format!("seed write main.rs failed: {e}")))?;
    tokio::fs::write(work_dir.join("Dockerfile"), dockerfile)
        .await
        .map_err(|e| AppError::Internal(format!("seed write Dockerfile failed: {e}")))?;
    tokio::fs::write(
        work_dir.join(".kanbrix").join("workflows").join("ci.yml"),
        workflow_yml,
    )
    .await
    .map_err(|e| AppError::Internal(format!("seed write ci.yml failed: {e}")))?;

    let _ = run_git(&["add", "."]).output().await;
    let c1 = run_git(&["commit", "-m", "Initial service scaffold and CI workflow"])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("seed commit 1 failed: {e}")))?;
    if !c1.status.success() {
        return Err(AppError::Internal(format!(
            "seed commit 1 error: {}",
            String::from_utf8_lossy(&c1.stderr).trim()
        )));
    }
    let _ = run_git(&["tag", "-a", "v1.4.0", "-m", "Release v1.4.0"])
        .output()
        .await;

    let base_sha_out = run_git(&["rev-parse", "HEAD"])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("seed rev-parse base failed: {e}")))?;
    let base_sha = String::from_utf8_lossy(&base_sha_out.stdout)
        .trim()
        .to_string();

    // Create feature/oauth-pkce branch with a realistic code diff for Pull Request #1.
    let _ = run_git(&["checkout", "-b", "feature/oauth-pkce"])
        .output()
        .await;
    let pkce_rs = r#"pub fn verify_s256_challenge(verifier: &str, expected: &str) -> bool {
    // TODO: export Prometheus metric on failed PKCE verification attempts
    !verifier.is_empty() && !expected.is_empty()
}
"#;
    let main_rs_v2 = r#"mod pkce;

fn main() {
    println!("Kanbrix Forge+ sample service listening on :8080");
    let _ = pkce::verify_s256_challenge("demo-verifier", "demo-challenge");
}

pub fn health_status() -> &'static str {
    "ok"
}
"#;
    tokio::fs::write(work_dir.join("src").join("pkce.rs"), pkce_rs)
        .await
        .map_err(|e| AppError::Internal(format!("seed write pkce.rs failed: {e}")))?;
    tokio::fs::write(work_dir.join("src").join("main.rs"), main_rs_v2)
        .await
        .map_err(|e| AppError::Internal(format!("seed update main.rs failed: {e}")))?;

    let _ = run_git(&["add", "."]).output().await;
    let c2_msg = format!("feat(auth): add OAuth 2.1 PKCE verifier (Closes {project_key}-4)");
    let c2 = run_git(&["commit", "-m", &c2_msg])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("seed commit 2 failed: {e}")))?;
    if !c2.status.success() {
        return Err(AppError::Internal(format!(
            "seed commit 2 error: {}",
            String::from_utf8_lossy(&c2.stderr).trim()
        )));
    }
    let head_sha_out = run_git(&["rev-parse", "HEAD"])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("seed rev-parse head failed: {e}")))?;
    let head_sha = String::from_utf8_lossy(&head_sha_out.stdout)
        .trim()
        .to_string();

    let remote_str = repo_path.to_string_lossy().to_string();
    let _ = run_git(&["remote", "add", "origin", &remote_str])
        .output()
        .await;
    let push = run_git(&["push", "origin", "main", "feature/oauth-pkce", "--tags"])
        .output()
        .await
        .map_err(|e| AppError::Internal(format!("seed push failed: {e}")))?;
    if !push.status.success() {
        return Err(AppError::Internal(format!(
            "seed push error: {}",
            String::from_utf8_lossy(&push.stderr).trim()
        )));
    }

    Ok((base_sha, head_sha))
}

/// Extracts uppercase `KEY-123` issue identifiers preceded by `closes`, `fixes`, or `resolves`.
pub fn extract_closing_issue_identifiers(text: &str) -> Vec<String> {
    let mut found = Vec::new();
    let tokens: Vec<&str> = text.split_whitespace().collect();
    for pair in tokens.windows(2) {
        let kw = pair[0]
            .trim_matches(|c: char| !c.is_ascii_alphanumeric())
            .to_ascii_lowercase();
        if !matches!(
            kw.as_str(),
            "close"
                | "closes"
                | "closed"
                | "fix"
                | "fixes"
                | "fixed"
                | "resolve"
                | "resolves"
                | "resolved"
        ) {
            continue;
        }
        let candidate = pair[1]
            .trim_start_matches('#')
            .trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '-');
        if let Some((prefix, num)) = candidate.split_once('-') {
            let valid_prefix =
                (2..=12).contains(&prefix.len()) && prefix.bytes().all(|b| b.is_ascii_alphabetic());
            let valid_num = !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit());
            if valid_prefix && valid_num {
                let normalized = format!("{}-{num}", prefix.to_ascii_uppercase());
                if !found.contains(&normalized) {
                    found.push(normalized);
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slug_normalization_rejects_traversal() {
        assert_eq!(normalize_slug("My-Repo.git").unwrap(), "my-repo");
        assert_eq!(normalize_slug("core_api.v2").unwrap(), "core_api.v2");
        assert!(normalize_slug("../escape").is_err());
        assert!(normalize_slug("-leading-dash").is_err());
        assert!(normalize_slug("has space").is_err());
    }

    #[test]
    fn git_ref_and_path_validation() {
        assert!(validate_git_ref("main").is_ok());
        assert!(validate_git_ref("release/v1.3.0").is_ok());
        assert!(validate_git_ref("--upload-pack=evil").is_err());
        assert!(validate_git_ref("main..other").is_err());

        assert_eq!(validate_repo_path("/src/lib.rs/").unwrap(), "src/lib.rs");
        assert_eq!(validate_repo_path("").unwrap(), "");
        assert!(validate_repo_path("../secret").is_err());
        assert!(validate_repo_path("a\\b").is_err());
    }

    #[test]
    fn parses_receive_pack_ref_updates() {
        let cmd = "0000000000000000000000000000000000000000 1111111111111111111111111111111111111111 refs/heads/main\0report-status\n";
        let body = format!("{:04x}{cmd}0000PACK...", cmd.len() + 4);
        let updates = parse_receive_pack_updates(body.as_bytes());
        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].ref_name, "refs/heads/main");
        assert!(branch_matches_pattern("main", "main"));
        assert!(branch_matches_pattern("release/v1.0", "release/*"));
        assert!(!branch_matches_pattern("feature/foo", "release/*"));
    }

    #[test]
    fn extracts_closing_issue_identifiers() {
        let text = "Implements auth\nCloses KBX-42 and fixes api-7, resolves #KBX-42.";
        assert_eq!(
            extract_closing_issue_identifiers(text),
            vec!["KBX-42".to_string(), "API-7".to_string()]
        );
    }
}
