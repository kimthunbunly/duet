//! Agents in their own git worktree (copane's `ai/TerminalPane.tsx` worktree menu items, tab
//! close, change count; `ai/MergeAgentModal.tsx`; the worktree helpers of `git/repo.ts`).
//!
//! An agent started "in a git worktree" works in a folder beside the repo,
//! `<repo>-<agent-slug>-<n>`, on its own branch `duet/<agent-slug>-<n>` made from HEAD. Its work
//! comes back with a merge commit into the main checkout's branch. Every call blocks: the app
//! runs them off the UI thread. The texts copane shows are in [`msg`].

use std::path::{Path, PathBuf};

use crate::git::{GitRepo, Run, first_error, parse_status};

/// Every agent worktree branch starts with this (copane: `copane/`).
pub const BRANCH_PREFIX: &str = "duet/";

/// An agent name as used in folder and branch names: lowercase, runs of anything but `a-z0-9`
/// become `-`, no `-` at either end; `agent` when nothing is left.
pub fn slug(name: &str) -> String {
    let s = slug_for_match(name);
    let s = s.trim_matches('-');
    if s.is_empty() { "agent".into() } else { s.to_string() }
}

/// Where an agent's worktree goes and what it's called.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeSpot {
    /// The worktree's folder: beside the repo, `<repo>-<slug>-<n>`.
    pub path: PathBuf,
    /// `duet/<slug>-<n>`.
    pub branch: String,
    /// Where the agent starts: the same subfolder of the worktree as `root` is of the repo.
    pub cwd: PathBuf,
}

/// Path, branch and starting folder for agent `name`'s `n`th worktree. `root` is the project
/// folder Duet opened, `top` the repo's top folder (`root` or one of its parents).
pub fn worktree_for(root: &Path, name: &str, n: usize, top: &Path) -> WorktreeSpot {
    let slug = slug(name);
    let base = top.file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let path = top.parent().unwrap_or(top).join(format!("{base}-{slug}-{n}"));
    let cwd = join_rel(&path, root.strip_prefix(top).unwrap_or(Path::new("")));
    WorktreeSpot { branch: format!("{BRANCH_PREFIX}{slug}-{n}"), cwd, path }
}

fn join_rel(base: &Path, rel: &Path) -> PathBuf {
    if rel.as_os_str().is_empty() { base.to_path_buf() } else { base.join(rel) }
}

/// The first spot from number `start` on (copane: open tabs of that agent + 1) whose folder
/// holds no worktree (`<path>/.git`) and whose branch doesn't exist (kept after its worktree
/// was removed).
pub fn next_worktree(repo: &GitRepo, root: &Path, name: &str, start: usize) -> WorktreeSpot {
    let mut n = start.max(1);
    loop {
        let wt = worktree_for(root, name, n, &repo.top);
        if !repo.fs.lexists(&wt.path.join(".git")) && !branch_exists(repo, &wt.branch) {
            return wt;
        }
        n += 1;
    }
}

pub fn branch_exists(repo: &GitRepo, name: &str) -> bool {
    repo.run_in(&repo.top, &["rev-parse", "--verify", "-q", &format!("refs/heads/{name}")]).ok
}

fn done(r: Run) -> Result<(), String> {
    if r.ok { Ok(()) } else { Err(first_error(if r.err.trim().is_empty() { &r.out } else { &r.err })) }
}

/// A new worktree at `path` on a new branch from HEAD (`git worktree add -b`).
pub fn add_worktree(repo: &GitRepo, path: &Path, branch: &str) -> Result<(), String> {
    done(repo.run_in(&repo.top, &["worktree", "add", "-b", branch, &path.to_string_lossy(), "HEAD"]))
}

/// "New <agent> in a git worktree": pick the next free spot from `start` and create it.
/// `Err` is git's error (show it with [`msg::create_failed`]).
pub fn create_agent_worktree(repo: &GitRepo, root: &Path, name: &str, start: usize) -> Result<WorktreeSpot, String> {
    let wt = next_worktree(repo, root, name, start);
    add_worktree(repo, &wt.path, &wt.branch)?;
    Ok(wt)
}

/// A linked worktree and its branch (`None` when detached).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: Option<String>,
}

/// `git worktree list --porcelain`: each worktree's folder and branch.
pub fn parse_worktrees(out: &str) -> Vec<Worktree> {
    out.split("\n\n")
        .filter_map(|block| {
            let path = block.lines().find_map(|l| l.strip_prefix("worktree "))?;
            let branch = block.lines().find_map(|l| l.strip_prefix("branch refs/heads/")).map(str::to_string);
            Some(Worktree { path: PathBuf::from(path), branch })
        })
        .collect()
}

/// The repo's other worktrees (not the main checkout).
pub fn worktrees(repo: &GitRepo) -> Vec<Worktree> {
    let r = repo.run_in(&repo.top, &["worktree", "list", "--porcelain"]);
    if !r.ok {
        return vec![];
    }
    let top = canon_on(repo, &repo.top);
    parse_worktrees(&r.out).into_iter().filter(|w| canon_on(repo, &w.path) != top).collect()
}

/// `p` with links resolved, on this machine; a server's paths are compared as git wrote them.
fn canon_on(repo: &GitRepo, p: &Path) -> PathBuf {
    if repo.fs.is_local() { canon(p) } else { p.to_path_buf() }
}

fn canon(p: &Path) -> PathBuf {
    p.canonicalize().unwrap_or_else(|_| p.to_path_buf())
}

/// An agent worktree left from before (its tab closed, or Duet restarted), to resume.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Leftover {
    pub path: PathBuf,
    pub branch: String,
    /// The agent slug in its branch (`duet/claude-code-4` → `claude-code`).
    pub slug: String,
    /// Where the agent starts: the project's subfolder inside the worktree.
    pub cwd: PathBuf,
}

/// Duet's worktrees (branch `duet/…`) whose branch no open tab has, for "Resume <agent> ⎇ <branch>".
pub fn leftover_worktrees(repo: &GitRepo, root: &Path, open_branches: &[&str]) -> Vec<Leftover> {
    let rel = canon_on(repo, root).strip_prefix(canon_on(repo, &repo.top)).map(Path::to_path_buf).unwrap_or_default();
    worktrees(repo)
        .into_iter()
        .filter_map(|w| {
            let branch = w.branch?;
            let slug = slug_of_branch(&branch)?.to_string();
            if open_branches.contains(&branch.as_str()) {
                return None;
            }
            Some(Leftover { cwd: join_rel(&w.path, &rel), path: w.path, branch, slug })
        })
        .collect()
}

/// The agent slug in a Duet branch: `duet/claude-4` → `claude`; `None` for other branches.
pub fn slug_of_branch(branch: &str) -> Option<&str> {
    let rest = branch.strip_prefix(BRANCH_PREFIX)?;
    let trimmed = rest.trim_end_matches(|c: char| c.is_ascii_digit());
    Some(match trimmed.strip_suffix('-') {
        Some(s) if trimmed.len() < rest.len() => s,
        _ => rest,
    })
}

/// Which configured agent a leftover belongs to: the one whose slug matches, else the first (0).
pub fn resume_choice(leftover_slug: &str, agent_names: &[&str]) -> usize {
    agent_names.iter().position(|n| slug_for_match(n) == leftover_slug).unwrap_or(0)
}

// copane matches with `name.toLowerCase().replace(/[^a-z0-9]+/g, "-")` (no trimming).
fn slug_for_match(name: &str) -> String {
    let mut out = String::new();
    for c in name.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    out
}

/// Arguments to resume an agent: Claude Code (`claude`) gets `--continue`, so it picks up its
/// last conversation in that folder.
pub fn resume_args(command: &str, args: &[String]) -> Vec<String> {
    let base = Path::new(command).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut out = args.to_vec();
    if base == "claude" && !args.iter().any(|a| a == "--continue") {
        out.push("--continue".into());
    }
    out
}

/// Remove a worktree folder (its branch stays). git refuses when it has uncommitted changes
/// unless `force`.
pub fn remove_worktree(repo: &GitRepo, path: &Path, force: bool) -> Result<(), String> {
    let p = path.to_string_lossy();
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    args.push(&p);
    done(repo.run_in(&repo.top, &args))
}

/// Where `branch` split from the main checkout's HEAD (`git merge-base`).
pub fn merge_base(repo: &GitRepo, branch: &str) -> Option<String> {
    let r = repo.run_in(&repo.top, &["merge-base", "HEAD", branch]);
    r.ok.then(|| r.out.trim().to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeStatus {
    Added,
    Modified,
    Deleted,
}

impl ChangeStatus {
    pub fn letter(self) -> char {
        match self {
            ChangeStatus::Added => 'A',
            ChangeStatus::Modified => 'M',
            ChangeStatus::Deleted => 'D',
        }
    }
}

/// A file an agent changed in its worktree since its branch split off.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeChange {
    /// Relative to the worktree, `/`-separated.
    pub rel: String,
    pub status: ChangeStatus,
}

fn uncommitted(repo: &GitRepo, dir: &Path) -> Vec<crate::git::StatusEntry> {
    let r = repo.run_in(dir, &["--no-optional-locks", "status", "--porcelain=v1", "-z", "-uall"]);
    if r.ok { parse_status(&r.out, dir).1 } else { vec![] }
}

/// Every file changed in `worktree` since `base`, committed or not, untracked files included;
/// sorted by path.
pub fn changes_since(repo: &GitRepo, worktree: &Path, base: &str) -> Vec<WorktreeChange> {
    let r = repo.run_in(worktree, &["diff", "--name-status", "--no-renames", "-z", base]);
    let mut out = std::collections::BTreeMap::new();
    if r.ok {
        let mut parts = r.out.split('\0');
        while let (Some(code), Some(rel)) = (parts.next(), parts.next()) {
            if rel.is_empty() {
                continue;
            }
            let status = match code.chars().next() {
                Some('A') => ChangeStatus::Added,
                Some('D') => ChangeStatus::Deleted,
                _ => ChangeStatus::Modified,
            };
            out.insert(rel.to_string(), status);
        }
    }
    for e in uncommitted(repo, worktree).into_iter().filter(|e| e.untracked) {
        out.insert(e.rel, ChangeStatus::Added);
    }
    out.into_iter().map(|(rel, status)| WorktreeChange { rel, status }).collect()
}

/// A unified diff without its `diff --git` / index / `---` / `+++` header lines.
fn strip_header(raw: &str) -> String {
    if raw.starts_with("@@") {
        return raw.to_string();
    }
    raw.find("\n@@").map(|i| raw[i + 1..].to_string()).unwrap_or_default()
}

/// The unified diff (from the first `@@`) of one file in `worktree` since `base`; a new,
/// untracked file shows whole.
pub fn diff_since(repo: &GitRepo, worktree: &Path, base: &str, change: &WorktreeChange) -> String {
    let untracked = change.status == ChangeStatus::Added && !repo.run_in(worktree, &["ls-files", "--error-unmatch", "--", &change.rel]).ok;
    let r = if untracked {
        // git diff can't see it against a commit: compare with nothing (exits 1 on a difference).
        repo.run_in(worktree, &["diff", "--no-color", "--no-index", "--", "/dev/null", &change.rel])
    } else {
        repo.run_in(worktree, &["diff", "--no-color", "--no-ext-diff", base, "--", &change.rel])
    };
    strip_header(&r.out)
}

/// What the merge dialog shows: where the branch split off and the files changed since.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    pub base: String,
    pub changes: Vec<WorktreeChange>,
}

/// The merge dialog's data. `Err` is [`msg::no_merge_base`].
pub fn review(repo: &GitRepo, worktree: &Path, branch: &str) -> Result<Review, String> {
    let base = merge_base(repo, branch).ok_or_else(|| msg::no_merge_base(branch))?;
    let changes = changes_since(repo, worktree, &base);
    Ok(Review { base, changes })
}

/// Every changed file with its diff (for showing them all at once).
pub fn review_diffs(repo: &GitRepo, worktree: &Path, review: &Review) -> Vec<(WorktreeChange, String)> {
    review.changes.iter().map(|c| (c.clone(), diff_since(repo, worktree, &review.base, c))).collect()
}

/// How many files a worktree agent changed since its branch split off (the tab's "· N").
pub fn changed_count(repo: &GitRepo, worktree: &Path, branch: &str) -> Option<usize> {
    let base = merge_base(repo, branch)?;
    Some(changes_since(repo, worktree, &base).len())
}

/// How many uncommitted files (untracked included) a checkout has.
pub fn uncommitted_count(repo: &GitRepo, dir: &Path) -> usize {
    uncommitted(repo, dir).len()
}

/// Commit everything in a (work)tree, untracked files too. Nothing to commit is not an error.
pub fn commit_all(repo: &GitRepo, dir: &Path, message: &str) -> Result<(), String> {
    if uncommitted(repo, dir).is_empty() {
        return Ok(());
    }
    done(repo.run_in(dir, &["add", "-A"]))?;
    done(repo.run_in_stdin(dir, &["commit", "-q", "-F", "-"], Some(message)))
}

/// The files git lists (tab-indented) under "…would be overwritten by merge:".
pub fn overwritten_files(err: &str) -> Vec<String> {
    let mut files = vec![];
    let mut in_list = false;
    for line in err.lines() {
        if line.to_lowercase().contains("would be overwritten by") {
            in_list = true;
        } else if in_list && line.starts_with('\t') {
            files.push(line.trim().to_string());
        } else {
            in_list = false;
        }
    }
    files
}

/// A merge that went through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Merged {
    /// A merge commit was made.
    Clean,
    /// git left conflict markers in this many files (resolve, then commit).
    Conflicts(usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MergeError {
    /// The agent's uncommitted work couldn't be committed in its worktree.
    AgentCommit(String),
    /// Your uncommitted files in the main checkout would be overwritten: git touched nothing.
    /// Offer [`commit_mine_and_merge`] (c) or Source control (s).
    Blocked { error: String, files: Vec<String> },
    /// Your uncommitted files couldn't be committed (in [`commit_mine_and_merge`]).
    MineCommit(String),
    Failed(String),
}

impl MergeError {
    /// The dialog's status line.
    pub fn message(&self) -> String {
        match self {
            MergeError::AgentCommit(e) => msg::agent_commit_failed(e),
            MergeError::Blocked { files, .. } => msg::merge_blocked(files),
            MergeError::MineCommit(e) => msg::mine_commit_failed(e),
            MergeError::Failed(e) => msg::merge_failed(e),
        }
    }
}

/// Merge a branch into the main checkout's current branch: always a merge commit
/// (`git merge --no-ff --no-edit`). Conflicts are left in the files.
pub fn merge_branch(repo: &GitRepo, branch: &str) -> Result<Merged, MergeError> {
    let r = repo.run_in(&repo.top, &["merge", "--no-ff", "--no-edit", branch]);
    if r.ok {
        return Ok(Merged::Clean);
    }
    let conflicts = uncommitted(repo, &repo.top).iter().filter(|e| e.conflict).count();
    if conflicts > 0 {
        return Ok(Merged::Conflicts(conflicts));
    }
    let files = overwritten_files(&r.err);
    if files.is_empty() {
        Err(MergeError::Failed(first_error(if r.err.trim().is_empty() { &r.out } else { &r.err })))
    } else {
        Err(MergeError::Blocked { error: first_error(&r.err), files })
    }
}

/// Merge (m): commit the agent's leftover work in its worktree ("Work from <agent>"), then merge
/// its branch into the main checkout. Stop the agent's CLI first, so it doesn't write meanwhile.
pub fn merge_agent(repo: &GitRepo, worktree: &Path, agent: &str, branch: &str) -> Result<Merged, MergeError> {
    commit_all(repo, worktree, &msg::agent_commit_message(agent)).map_err(MergeError::AgentCommit)?;
    merge_branch(repo, branch)
}

/// Commit mine & merge (c), after [`MergeError::Blocked`]: commit everything uncommitted in the
/// main checkout ("Your work before merging <branch>"), then [`merge_agent`] again.
pub fn commit_mine_and_merge(repo: &GitRepo, worktree: &Path, agent: &str, branch: &str) -> Result<Merged, MergeError> {
    commit_all(repo, &repo.top, &msg::mine_commit_message(branch)).map_err(MergeError::MineCommit)?;
    merge_agent(repo, worktree, agent, branch)
}

/// Discard (d): throw the agent's work away: force-remove its worktree, then force-delete its
/// branch. `Err` (worktree not removed) shows as [`msg::remove_failed`]; like copane, a failed
/// branch delete after that is ignored.
pub fn discard(repo: &GitRepo, worktree: &Path, branch: &str) -> Result<(), String> {
    remove_worktree(repo, worktree, true)?;
    let _ = repo.delete_branch(branch, true);
    Ok(())
}

/// After a merge, "Remove and close": remove the worktree (not forced: anything new since keeps
/// it), then delete the merged branch (`-d`). `Err` shows as [`msg::merged_worktree_kept`].
pub fn remove_after_merge(repo: &GitRepo, worktree: &Path, branch: &str) -> Result<(), String> {
    remove_worktree(repo, worktree, false)?;
    let _ = repo.delete_branch(branch, false);
    Ok(())
}

/// Closing a worktree tab, "Remove worktree" (r): remove the folder (not forced), keep the branch.
pub fn remove_on_close(repo: &GitRepo, worktree: &Path) -> Result<(), String> {
    remove_worktree(repo, worktree, false)
}

/// The texts copane shows around worktree agents.
pub mod msg {
    use std::path::Path;

    fn files(n: usize) -> &'static str {
        if n == 1 { "file" } else { "files" }
    }

    // ---- the + menu ----
    pub fn new_agent(name: &str) -> String {
        format!("New {name}")
    }
    pub fn new_in_worktree(name: &str) -> String {
        format!("New {name} in a git worktree")
    }
    pub fn resume(name: &str, branch: &str) -> String {
        format!("Resume {name} ⎇ {branch}")
    }
    pub fn creating(path: &Path) -> String {
        format!("Creating worktree {}…", path.display())
    }
    pub fn create_failed(err: &str) -> String {
        format!("Could not create the worktree: {err}")
    }
    pub fn created(name: &str, path: &Path, branch: &str) -> String {
        format!("{name} works in {} on branch {branch}", path.display())
    }

    /// A tab's label: `claude ⎇ claude-2` for branch `duet/claude-2`.
    pub fn tab_label(name: &str, branch: Option<&str>) -> String {
        match branch {
            Some(b) => format!("{name} ⎇ {}", b.strip_prefix(super::BRANCH_PREFIX).unwrap_or(b)),
            None => name.to_string(),
        }
    }

    // ---- closing a worktree tab ----
    pub fn close_title(tab_label: &str) -> String {
        format!("Close {tab_label}")
    }
    pub fn close_body(worktree: &Path, branch: &str) -> String {
        format!(
            "It works in {}. Review and merge its work into your branch first, or remove that worktree (its branch {branch} stays, with any commits)?",
            worktree.display()
        )
    }
    pub const CLOSE_MERGE: &str = "Review & merge first"; // m
    pub const CLOSE_REMOVE: &str = "Remove worktree"; // r
    pub const CLOSE_KEEP: &str = "Keep worktree"; // k
    pub const CANCEL: &str = "Cancel"; // Esc
    pub fn close_removed(worktree: &Path, branch: &str) -> String {
        format!("Removed {} (branch {branch} kept)", worktree.display())
    }
    pub fn close_kept(err: &str) -> String {
        format!("Worktree kept: {err}")
    }
    pub const ONLY_AGENT: &str = "This is the only agent; restart it instead (right-click › Restart)";

    // ---- the merge dialog ----
    pub const MERGE_COMMAND_TITLE: &str = "AI: review & merge this agent's worktree";
    pub const NOT_A_WORKTREE_AGENT: &str = "The visible agent doesn't work in its own worktree (Ctrl+Alt+N › … in a git worktree)";
    pub const NOTHING_TO_MERGE_TITLE: &str = "Review & merge";
    pub const NOTHING_TO_MERGE: &str =
        "This agent doesn't work in its own git worktree, so there is nothing to merge: its changes are already in your project.";
    /// `into`: the main checkout's branch (`None`: "your branch").
    pub fn merge_title(name: &str, branch: &str, into: Option<&str>) -> String {
        format!("Review & merge {name} ({branch}) into {}", into.unwrap_or("your branch"))
    }
    pub const MERGE_BUTTON: &str = "Merge (m)";
    pub const DISCARD_BUTTON: &str = "Discard (d)";
    pub const COMMIT_MINE_BUTTON: &str = "Commit mine & merge (c)";
    pub const SOURCE_CONTROL_BUTTON: &str = "Source control (s)";
    pub const READING: &str = "Reading the agent's changes…";
    pub const NO_CHANGES: &str = "No changes yet: the agent hasn't changed any files.";
    pub const HINT: &str = "↑↓ file · Enter open · m merge into your branch · d discard · Esc close";
    pub fn no_merge_base(branch: &str) -> String {
        format!("Can't find where {branch} split off")
    }
    pub const MERGING: &str = "Stopping the agent, then merging…";
    pub fn agent_commit_message(agent: &str) -> String {
        format!("Work from {agent}")
    }
    pub fn agent_commit_failed(err: &str) -> String {
        format!("Couldn't commit the agent's leftover work: {err}")
    }
    /// Up to three names, then `+N more`.
    pub fn merge_blocked(blocked: &[String]) -> String {
        let mut names = blocked.iter().take(3).cloned().collect::<Vec<_>>().join(", ");
        if blocked.len() > 3 {
            names.push_str(&format!(" +{} more", blocked.len() - 3));
        }
        format!("Not merged: your uncommitted changes to {names} would be overwritten. c commit them and merge · s Source control")
    }
    pub fn merge_failed(err: &str) -> String {
        format!("Merge failed: {err}")
    }
    pub fn merge_conflicts(n: usize) -> String {
        format!("Merge has conflicts in {n} {}: resolve them with the bar in each file (Alt+1/2/3), then commit", files(n))
    }
    pub fn mine_commit_message(branch: &str) -> String {
        format!("Your work before merging {branch}")
    }
    pub fn commit_mine_confirm(n: usize, branch: &str) -> String {
        format!("Commit all {n} uncommitted {} in your project (\"{}\"), then merge? (y/n)", files(n), mine_commit_message(branch))
    }
    pub const COMMITTING_MINE: &str = "Committing your changes…";
    pub fn mine_commit_failed(err: &str) -> String {
        format!("Couldn't commit your changes: {err}")
    }
    pub fn discard_confirm(n: usize, branch: &str) -> String {
        format!("Throw away {n} changed {}, the worktree and branch {branch} for good? (y/n)", files(n))
    }
    pub fn remove_failed(err: &str) -> String {
        format!("Couldn't remove the worktree: {err}")
    }
    pub fn discarded(name: &str, branch: &str) -> String {
        format!("Discarded {name}'s work ({branch})")
    }

    // ---- after a merge ----
    pub const MERGED_TITLE: &str = "Merged";
    pub fn merged_body(n: usize, branch: &str) -> String {
        format!("Merged {n} changed {} from {branch}. Remove the worktree and the branch, and close the agent's tab?", files(n))
    }
    pub const MERGED_REMOVE: &str = "Remove and close"; // r
    pub const MERGED_KEEP: &str = "Keep them"; // k
    pub fn merged_removed(branch: &str) -> String {
        format!("Merged {branch} and removed its worktree")
    }
    pub fn merged_worktree_kept(err: &str) -> String {
        format!("Merged; worktree kept: {err}")
    }
    pub fn merged_kept(branch: &str) -> String {
        format!("Merged {branch}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::tests::{fixture, tempdir::Dir};
    use crate::git::tests::git;

    /// A repo in `<tmp>/app` (worktrees land beside it, inside the temp dir).
    fn setup() -> (Dir, GitRepo) {
        let d = fixture(&[("app/a.txt", "a\n"), ("app/b.txt", "b\n")]);
        let app = d.path().join("app");
        git(&app, &["init", "-q", "-b", "main"]);
        git(&app, &["config", "user.name", "t"]);
        git(&app, &["config", "user.email", "t@t"]);
        git(&app, &["config", "commit.gpgsign", "false"]);
        git(&app, &["add", "-A"]);
        git(&app, &["commit", "-qm", "init"]);
        let repo = GitRepo::discover(&crate::pfs::local(), &app).unwrap();
        (d, repo)
    }

    fn out(dir: &Path, args: &[&str]) -> String {
        crate::git::run_git(dir, args).out
    }

    /// An agent worktree with a committed edit (a.txt), an uncommitted one (b.txt) and a new file.
    fn agent_with_work(repo: &GitRepo) -> WorktreeSpot {
        let wt = create_agent_worktree(repo, &repo.top, "second", 1).unwrap();
        std::fs::write(wt.path.join("a.txt"), "a by agent\n").unwrap();
        git(&wt.path, &["commit", "-qam", "agent a"]);
        std::fs::write(wt.path.join("b.txt"), "b by agent\n").unwrap();
        std::fs::write(wt.path.join("new.txt"), "new\n").unwrap();
        wt
    }

    #[test]
    fn paths_and_names() {
        let wt = worktree_for(Path::new("/work/app"), "Claude Code", 2, Path::new("/work/app"));
        assert_eq!(wt.path, PathBuf::from("/work/app-claude-code-2"));
        assert_eq!(wt.branch, "duet/claude-code-2");
        assert_eq!(wt.cwd, PathBuf::from("/work/app-claude-code-2"));
        let wt = worktree_for(Path::new("/work/mono/pkg/app"), "claude", 1, Path::new("/work/mono"));
        assert_eq!(wt.path, PathBuf::from("/work/mono-claude-1"));
        assert_eq!(wt.cwd, PathBuf::from("/work/mono-claude-1/pkg/app"));
        assert_eq!(slug("  !!"), "agent");
        assert_eq!(slug_of_branch("duet/claude-code-4"), Some("claude-code"));
        assert_eq!(slug_of_branch("copane/x-1"), None);
        assert_eq!(resume_choice("codex", &["claude", "Codex"]), 1);
        assert_eq!(resume_choice("other", &["claude", "codex"]), 0);
        assert_eq!(resume_args("/usr/bin/claude", &[]), vec!["--continue"]);
        assert_eq!(resume_args("codex", &["x".into()]), vec!["x"]);
        assert_eq!(msg::tab_label("second", Some("duet/second-1")), "second ⎇ second-1");
        let many: Vec<String> = ["a", "b", "c", "d", "e"].map(String::from).to_vec();
        assert!(msg::merge_blocked(&many).contains("to a, b, c +2 more would be overwritten"));
        assert_eq!(msg::merge_conflicts(1), "Merge has conflicts in 1 file: resolve them with the bar in each file (Alt+1/2/3), then commit");
    }

    #[test]
    fn create_skips_taken_numbers() {
        let (d, repo) = setup();
        let wt = create_agent_worktree(&repo, &repo.top, "second", 1).unwrap();
        assert_eq!(wt.path, d.path().join("app-second-1"));
        assert!(wt.path.join("a.txt").exists());
        assert_eq!(out(&wt.path, &["branch", "--show-current"]).trim(), "duet/second-1");
        // A branch kept after its worktree was removed, and a folder holding a worktree: both skipped.
        git(&repo.top, &["branch", "duet/second-2"]);
        std::fs::create_dir_all(d.path().join("app-second-3")).unwrap();
        std::fs::write(d.path().join("app-second-3/.git"), "gitdir: x\n").unwrap();
        let wt = create_agent_worktree(&repo, &repo.top, "second", 1).unwrap();
        assert_eq!(wt.branch, "duet/second-4");
        assert_eq!(wt.path, d.path().join("app-second-4"));
    }

    #[test]
    fn leftovers_and_remove_on_close() {
        let (_d, repo) = setup();
        let a = create_agent_worktree(&repo, &repo.top, "claude", 1).unwrap();
        let b = create_agent_worktree(&repo, &repo.top, "codex", 1).unwrap();
        // Not Duet's: not offered.
        git(&repo.top, &["worktree", "add", "-q", "-b", "other", &repo.top.with_file_name("app-other").to_string_lossy()]);
        let left = leftover_worktrees(&repo, &repo.top, &["duet/codex-1"]);
        assert_eq!(left.len(), 1);
        assert_eq!((left[0].branch.as_str(), left[0].slug.as_str()), ("duet/claude-1", "claude"));
        assert_eq!(canon(&left[0].path), canon(&a.path));
        assert_eq!(canon(&left[0].cwd), canon(&a.cwd));
        assert_eq!(leftover_worktrees(&repo, &repo.top, &[]).len(), 2);
        // Remove on close: the folder goes, the branch stays; refused with uncommitted work.
        std::fs::write(b.path.join("x.txt"), "x").unwrap();
        assert!(remove_on_close(&repo, &b.path).is_err());
        assert!(b.path.exists());
        remove_on_close(&repo, &a.path).unwrap();
        assert!(!a.path.exists());
        assert!(branch_exists(&repo, "duet/claude-1"));
        assert_eq!(leftover_worktrees(&repo, &repo.top, &[]).len(), 1);
    }

    #[test]
    fn count_review_merge_and_remove() {
        let (_d, repo) = setup();
        let wt = agent_with_work(&repo);
        assert_eq!(changed_count(&repo, &wt.path, &wt.branch), Some(3));
        let rv = review(&repo, &wt.path, &wt.branch).unwrap();
        let rows: Vec<String> = rv.changes.iter().map(|c| format!("{} {}", c.status.letter(), c.rel)).collect();
        assert_eq!(rows, ["M a.txt", "M b.txt", "A new.txt"]);
        let diffs = review_diffs(&repo, &wt.path, &rv);
        assert!(diffs[0].1.starts_with("@@") && diffs[0].1.contains("+a by agent"));
        assert!(diffs[1].1.contains("-b\n+b by agent"));
        assert!(diffs[2].1.starts_with("@@") && diffs[2].1.contains("+new"));
        assert!(review(&repo, &wt.path, "duet/nope-1").unwrap_err().contains("Can't find where duet/nope-1 split off"));

        assert_eq!(merge_agent(&repo, &wt.path, "second", &wt.branch), Ok(Merged::Clean));
        assert_eq!(std::fs::read_to_string(repo.top.join("b.txt")).unwrap(), "b by agent\n");
        assert_eq!(std::fs::read_to_string(repo.top.join("new.txt")).unwrap(), "new\n");
        assert!(out(&repo.top, &["log", "--format=%s", "-1"]).contains("Merge branch 'duet/second-1'"));
        assert!(out(&repo.top, &["log", "--format=%s"]).contains("Work from second"));
        assert_eq!(changed_count(&repo, &wt.path, &wt.branch), Some(0));

        remove_after_merge(&repo, &wt.path, &wt.branch).unwrap();
        assert!(!wt.path.exists());
        assert!(!branch_exists(&repo, &wt.branch));
    }

    #[test]
    fn merge_blocked_by_dirty_checkout_then_commit_mine_and_merge() {
        let (_d, repo) = setup();
        let wt = agent_with_work(&repo);
        std::fs::write(repo.top.join("b.txt"), "b mine\n").unwrap();
        let err = merge_agent(&repo, &wt.path, "second", &wt.branch).unwrap_err();
        let MergeError::Blocked { files, .. } = &err else { panic!("{err:?}") };
        assert_eq!(files, &["b.txt"]);
        assert!(err.message().starts_with("Not merged: your uncommitted changes to b.txt would be overwritten."));
        assert_eq!(std::fs::read_to_string(repo.top.join("b.txt")).unwrap(), "b mine\n");
        assert_eq!(uncommitted_count(&repo, &repo.top), 1);
        assert_eq!(msg::commit_mine_confirm(1, &wt.branch), "Commit all 1 uncommitted file in your project (\"Your work before merging duet/second-1\"), then merge? (y/n)");

        // Both sides changed b.txt: committed, then merged with a conflict.
        assert_eq!(commit_mine_and_merge(&repo, &wt.path, "second", &wt.branch), Ok(Merged::Conflicts(1)));
        assert!(out(&repo.top, &["log", "--format=%s", "-1"]).contains("Your work before merging duet/second-1"));
        assert!(std::fs::read_to_string(repo.top.join("b.txt")).unwrap().contains("<<<<<<<"));
    }

    #[test]
    fn commit_mine_and_merge_clean() {
        let (_d, repo) = setup();
        let wt = create_agent_worktree(&repo, &repo.top, "second", 1).unwrap();
        std::fs::write(wt.path.join("new.txt"), "agent\n").unwrap();
        // Your own untracked new.txt would be overwritten.
        std::fs::write(repo.top.join("new.txt"), "agent\n").unwrap();
        let err = merge_agent(&repo, &wt.path, "second", &wt.branch).unwrap_err();
        assert!(matches!(&err, MergeError::Blocked { files, .. } if files == &["new.txt"]), "{err:?}");
        // Same content on both sides: the merge goes through after committing yours.
        assert_eq!(commit_mine_and_merge(&repo, &wt.path, "second", &wt.branch), Ok(Merged::Clean));
        assert!(out(&repo.top, &["log", "--format=%s", "-1"]).contains("Merge branch 'duet/second-1'"));
    }

    #[test]
    fn discard_removes_worktree_and_branch() {
        let (_d, repo) = setup();
        let wt = agent_with_work(&repo);
        discard(&repo, &wt.path, &wt.branch).unwrap();
        assert!(!wt.path.exists());
        assert!(!branch_exists(&repo, &wt.branch));
        assert_eq!(std::fs::read_to_string(repo.top.join("b.txt")).unwrap(), "b\n");
        assert!(worktrees(&repo).is_empty());
    }
}
