use crate::config::Config;
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

pub const HUB_TITLE: &str = "Memory Map";
pub const WORKING_TITLE: &str = "Session Working Memory";
pub const WORKING_CAT: &str = "Session Working Memory";

#[derive(Clone)]
pub struct Note {
    pub path: PathBuf,
    pub slug: String, // filename stem
    pub title: String,
    pub tags: String,
    pub category: String,
    pub updated: String,
    pub created: String,
    pub description: String,
    pub body: String,
    pub text: String,
    pub summary: String,
    pub salience: f32,
    pub recall_count: i32,
    pub last_recalled: String,
}

// ---------- dates (no chrono) ----------
pub fn today() -> String {
    let secs = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64;
    let days = secs / 86400;
    // civil_from_days (Howard Hinnant)
    let z = days + 719468;
    let era = if z >= 0 { z } else { z - 146096 } / 146097;
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{:04}-{:02}-{:02}", y, m, d)
}

// ---------- names ----------
pub fn slug(title: &str) -> String {
    let mut s = String::new();
    for ch in title.trim().to_lowercase().chars() {
        if ch.is_alphanumeric() {
            s.push(ch);
        } else if ch.is_whitespace() || ch == '-' || ch == '_' {
            if !s.ends_with('-') {
                s.push('-');
            }
        }
    }
    let s = s.trim_matches('-').to_string();
    if s.is_empty() { "untitled".into() } else { s }
}

pub fn fname(title: &str) -> String {
    let mut s = String::new();
    for ch in title.chars() {
        if "/\\:#|^[]".contains(ch) || ch == '\0' {
            if !s.ends_with('-') {
                s.push('-');
            }
        } else {
            s.push(ch);
        }
    }
    let s = s.trim().trim_matches('.').to_string();
    if s.is_empty() { "untitled".into() } else { s }
}

fn clean_category(cat: &str) -> String {
    // strip Obsidian-illegal chars from category names
    let mut s = String::new();
    for ch in cat.chars() {
        if ":#|^[]".contains(ch) {
            s.push(' ');
        } else {
            s.push(ch);
        }
    }
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn category_title(cat: &str) -> String {
    format!("Category - {}", fname(cat))
}

// ---------- parsing ----------
pub fn parse(path: &Path) -> std::io::Result<Note> {
    let text = fs::read_to_string(path)?;
    let mut meta: HashMap<String, String> = HashMap::new();
    let body;
    if let Some(rest) = text.strip_prefix("---\n") {
        if let Some(end) = rest.find("\n---") {
            let fm = &rest[..end];
            for line in fm.lines() {
                if let Some((k, v)) = line.split_once(':') {
                    meta.insert(k.trim().to_string(), v.trim().to_string());
                }
            }
            let after = &rest[end + 4..];
            body = after.trim_start_matches('\n').to_string();
        } else {
            body = text.clone();
        }
    } else {
        body = text.clone();
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("").to_string();
    let title = meta.get("title").cloned().unwrap_or_else(|| stem.clone());
    let mut description = String::new();
    for line in body.lines() {
        let l = line.trim();
        if !l.is_empty() && !l.starts_with('#') && !l.starts_with("Part of") && !l.starts_with("See also") {
            description = l.to_string();
            break;
        }
    }

    // Parse frontmatter fields with defaults
    let summary = meta.get("summary").cloned().unwrap_or_default();
    let salience_str = meta.get("salience").cloned().unwrap_or("0.5".to_string());
    let salience = salience_str.parse::<f32>().unwrap_or(0.5);
    let recall_count_str = meta.get("recall_count").cloned().unwrap_or("0".to_string());
    let recall_count = recall_count_str.parse::<i32>().unwrap_or(0);
    let last_recalled = meta.get("last_recalled").cloned().unwrap_or_default();

    Ok(Note {
        path: path.to_path_buf(),
        slug: stem,
        title,
        tags: meta.get("tags").cloned().unwrap_or_default(),
        category: meta.get("category").cloned().unwrap_or_default(),
        updated: meta.get("updated").cloned().unwrap_or_default(),
        created: meta.get("created").cloned().unwrap_or_default(),
        description,
        body: body.trim().to_string(),
        text,
        summary,
        salience,
        recall_count,
        last_recalled,
    })
}

// Parse wikilinks from body text
pub fn parse_wikilinks(body: &str) -> Vec<String> {
    let mut links = Vec::new();
    let re = regex::Regex::new(r"\[\[([^\]|]+)(?:\|([^\]]+))?\]\]").unwrap();
    for cap in re.captures_iter(body) {
        links.push(cap[1].to_string());
    }
    links
}

// Get associated memories for a note
pub fn get_associated_memories(cfg: &Config, note: &Note, max_chars: usize) -> String {
    let mut associated_text = String::new();
    let mut total_chars = 0;

    // Parse wikilinks from the note body
    let links = parse_wikilinks(&note.body);

    // Look up up to 2 linked notes
    let mut linked_notes = Vec::new();
    for link in links.into_iter().take(2) {
        if let Some(associated_note) = find(cfg, &link) {
            linked_notes.push(associated_note);
        }
    }

    // Add associated memories block
    if !linked_notes.is_empty() {
        associated_text.push_str("\n\nAssociated Memories:\n");
        for note in linked_notes {
            // Use summary if available, otherwise first 200 chars
            let content = if !note.summary.is_empty() {
                note.summary.clone()
            } else {
                note.body.chars().take(200).collect::<String>()
            };

            // Check if we have space for this content
            let content_len = content.len() + 20; // +20 for formatting
            if total_chars + content_len > max_chars {
                break;
            }

            associated_text.push_str(&format!("- {}\n", content));
            total_chars += content_len;
        }
    }

    associated_text
}

// Update note with recall stats
pub fn update_recall_stats(cfg: &Config, note: &Note) -> Note {
    let mut updated_note = note.clone();
    updated_note.recall_count += 1;
    updated_note.salience = (updated_note.salience + 0.05).min(1.0); // Boost salience by 0.05, capped at 1.0
    updated_note.last_recalled = today();

    // Update the note file with new stats
    update_note_file(cfg, &updated_note);

    updated_note
}

// Update the note file with new frontmatter values
fn update_note_file(cfg: &Config, note: &Note) -> std::io::Result<()> {
    let mut frontmatter = String::new();
    frontmatter.push_str("---\n");
    frontmatter.push_str(&format!("title: {}\n", note.title));
    if !note.summary.is_empty() {
        frontmatter.push_str(&format!("summary: {}\n", note.summary));
    }
    frontmatter.push_str(&format!("salience: {}\n", note.salience));
    frontmatter.push_str(&format!("recall_count: {}\n", note.recall_count));
    frontmatter.push_str(&format!("last_recalled: {}\n", note.last_recalled));
    frontmatter.push_str("---\n\n");

    let content = format!("{}\n{}", frontmatter, note.body);
    fs::write(&note.path, content)
}

type Cache = Mutex<HashMap<PathBuf, (SystemTime, Note)>>;
fn cache() -> &'static Cache {
    static C: OnceLock<Cache> = OnceLock::new();
    C.get_or_init(|| Mutex::new(HashMap::new()))
}

// long-term notes (auto-recall source)
pub fn all_notes(cfg: &Config) -> Vec<Note> {
    notes_in(cfg, &cfg.mem_dir())
}
// short-term / working notes (read on demand only)
pub fn st_notes(cfg: &Config) -> Vec<Note> {
    notes_in(cfg, &cfg.st_dir())
}
fn notes_in(_cfg: &Config, dir: &Path) -> Vec<Note> {
    let _ = fs::create_dir_all(dir);
    let skip = ["_index.txt", "catalog.txt", "Rules.txt", &format!("{HUB_TITLE}.txt")]
        .map(|s| s.to_string());
    let mut out = Vec::new();
    let mut seen: Vec<PathBuf> = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return out,
    };
    let mut names: Vec<_> = entries.filter_map(|e| e.ok().map(|e| e.path())).collect();
    names.sort();
    let mut c = cache().lock().unwrap();
    for path in names {
        let fname_s = path.file_name().and_then(|s| s.to_str()).unwrap_or("").to_string();
        if !fname_s.ends_with(".txt") || skip.contains(&fname_s) {
            continue;
        }
        if fname_s.starts_with("Category - ")
            && fs::read_to_string(&path).map(|s| s.contains("diet-generated-category: true")).unwrap_or(false)
        {
            continue;
        }
        let mt = match fs::metadata(&path).and_then(|m| m.modified()) {
            Ok(m) => m,
            Err(_) => continue,
        };
        seen.push(path.clone());
        if let Some((cmt, note)) = c.get(&path) {
            if *cmt == mt {
                out.push(note.clone());
                continue;
            }
        }
        if let Ok(note) = parse(&path) {
            c.insert(path.clone(), (mt, note.clone()));
            out.push(note);
        }
    }
    c.retain(|p, _| seen.contains(p));
    out
}

pub fn find<'a>(cfg: &Config, title: &str) -> Option<Note> {
    let want = slug(title);
    let tl = title.trim().to_lowercase();
    // search long-term first, then short-term, so memory_read reaches both vaults
    all_notes(cfg)
        .into_iter()
        .chain(st_notes(cfg))
        .find(|n| n.slug == want || n.title.to_lowercase() == tl)
}

// ---------- similarity (dedup) ----------
fn words(s: &str) -> Vec<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_string())
        .collect()
}
fn jaccard(a: &[String], b: &[String]) -> f64 {
    use std::collections::HashSet;
    let sa: HashSet<_> = a.iter().collect();
    let sb: HashSet<_> = b.iter().collect();
    if sa.is_empty() || sb.is_empty() {
        return 0.0;
    }
    let inter = sa.intersection(&sb).count() as f64;
    let uni = sa.union(&sb).count() as f64;
    inter / uni
}

/// returns (note, kind) kind = "exact" | "similar"
pub fn find_similar(cfg: &Config, title: &str, content: &str) -> Option<(Note, &'static str)> {
    if let Some(n) = find(cfg, title) {
        return Some((n, "exact"));
    }
    let tw = words(title);
    let bw = words(content);
    let mut best: Option<Note> = None;
    let mut best_r = 0.0f64;
    for n in all_notes(cfg) {
        let mut r = jaccard(&tw, &words(&n.title));
        if !bw.is_empty() && !n.body.is_empty() {
            let br = jaccard(&bw, &words(&n.body));
            if br > 0.8 {
                r = r.max(0.9);
            }
        }
        if r > best_r {
            best_r = r;
            best = Some(n);
        }
    }
    if best_r >= 0.62 {
        best.map(|n| (n, "similar"))
    } else {
        None
    }
}

// ---------- ranked search ----------
// Automatic per-message recall. Off by default: the notes it found were mostly the system
// prompt notes already loaded every request. The memory_search tool is unaffected.
// Set DIET_RECALL=1 to turn it back on.
pub fn auto_recall(cfg: &Config, query: &str, limit: usize) -> Vec<Note> {
    if std::env::var("DIET_RECALL").map(|v| v == "1").unwrap_or(false) {
        search_notes(cfg, query, limit)
    } else {
        Vec::new()
    }
}

pub fn search_notes(cfg: &Config, query: &str, limit: usize) -> Vec<Note> {
    let raw = query.to_lowercase();
    // Keep only meaningful query terms: 3+ chars and not a common stopword.
    // Short/common words ("is", "the", "on") otherwise match any prose body and
    // make an unrelated note surface on every prompt.
    let terms: Vec<String> = raw
        .split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 3 && !is_stopword(t))
        .map(|t| t.to_string())
        .collect();
    // No content words at all → recall nothing rather than everything.
    if terms.is_empty() {
        return Vec::new();
    }
    let mut scored: Vec<(i64, String, Note)> = Vec::new();
    for n in all_notes(cfg) {
        if n.category == WORKING_CAT {
            continue; // session working memory is recall-on-demand, not auto-injected
        }
        let title = n.title.to_lowercase();
        let tagcat = format!("{} {}", n.tags, n.category).to_lowercase();
        let body = n.body.to_lowercase();
        let mut score = 0i64;
        // Weighted, not counted: short words (3-5 chars, e.g. "home", "back",
        // "file") are common across unrelated prose and worth half a point;
        // only longer, more specific words count as full evidence of a real
        // topic match. Prevents a prose-heavy note from matching any prompt
        // that happens to share two throwaway words with its body.
        let mut matched_weight = 0.0f64;
        for t in &terms {
            let mut hit = false;
            if title.contains(t) {
                score += 5;
                hit = true;
            }
            if tagcat.contains(t) {
                score += 2;
                hit = true;
            }
            if body.contains(t.as_str()) {
                // count occurrences, but cap so one prose-heavy note can't dominate
                score += body.matches(t.as_str()).count().min(3) as i64;
                hit = true;
            }
            if hit {
                matched_weight += if t.len() >= 6 { 1.0 } else { 0.5 };
            }
        }
        if title.contains(&raw) {
            score += 3;
        }
        // Relevance floor: a title hit, or enough weighted content-word
        // overlap. A tag/category hit alone is too generic (e.g. a category
        // word like "repo" would then match almost any coding prompt) so it
        // only counts via the matched_weight path below.
        let strong = term_in(&terms, &title);
        if (strong && score > 0) || matched_weight >= 2.0 {
            scored.push((score, n.updated.clone(), n));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.cmp(&a.1)));
    scored.into_iter().take(limit).map(|(_, _, n)| n).collect()
}

fn term_in(terms: &[String], hay: &str) -> bool {
    terms.iter().any(|t| hay.contains(t.as_str()))
}

fn is_stopword(t: &str) -> bool {
    const STOP: &[&str] = &[
        "the", "and", "for", "are", "but", "not", "you", "all", "any", "can",
        "had", "has", "have", "was", "were", "with", "that", "this", "then",
        "they", "them", "there", "here", "what", "when", "why", "how", "who",
        "its", "it's", "your", "our", "out", "off", "did", "does", "done",
        "get", "got", "into", "from", "just", "like", "now", "new", "use",
        "using", "used", "still", "been", "being", "would", "could", "should",
        "about", "which", "where", "while", "than", "too", "very", "also",
    ];
    STOP.contains(&t)
}

// ---------- writing ----------
fn as_list(s: &str) -> Vec<String> {
    s.split(',').map(|x| x.trim().to_string()).filter(|x| !x.is_empty()).collect()
}

pub fn write_note(
    cfg: &Config,
    title: &str,
    content: &str,
    tags: &str,
    created: Option<&str>,
    category: &str,
    related: &str,
    path_override: Option<&Path>,
) -> PathBuf {
    let path = path_override
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| cfg.mem_dir().join(format!("{}.txt", fname(title))));
    let tags = as_list(tags);
    let category = clean_category(category);
    let related = as_list(related);
    let mut taglist = vec!["diet-memory".to_string()];
    for t in tags {
        if t != "diet-memory" {
            taglist.push(t);
        }
    }
    let mut out = String::new();
    out.push_str("---\n");
    out.push_str(&format!("title: {title}\n"));
    out.push_str(&format!("tags: [{}]\n", taglist.join(", ")));
    if !category.is_empty() {
        out.push_str(&format!("category: {category}\n"));
    }
    out.push_str(&format!("created: {}\n", created.unwrap_or(&today())));
    out.push_str(&format!("updated: {}\n", today()));
    out.push_str("---\n\n");
    out.push_str(&format!("# {title}\n\n"));
    out.push_str(content.trim());
    out.push('\n');
    if !related.is_empty() {
        let links: Vec<String> = related.iter().map(|r| format!("[[{r}]]")).collect();
        out.push_str(&format!("\nSee also: {}\n", links.join(", ")));
    }
    let mut backlinks = format!("Part of [[{HUB_TITLE}]]");
    if !category.is_empty() {
        backlinks.push_str(&format!(" · [[{}]]", category_title(&category)));
    }
    out.push_str(&backlinks);
    out.push('\n');
    let _ = fs::create_dir_all(cfg.mem_dir());
    let _ = fs::write(&path, out);
    path
}

// ---------- session working memory (compaction target) ----------
// Trimmed-out context is parked here so the live window stays small but nothing
// is lost: it lands in the Obsidian vault and the agent can memory_read it back.
// Excluded from auto-recall (see search_notes) so it doesn't crowd the window.
const ROTATE_AT: usize = 200 * 1024;
const ROTATE_KEEP: usize = 64 * 1024;

pub fn offload_working(cfg: &Config, content: &str) -> String {
    let path = cfg.st_dir().join(format!("{}.txt", fname(WORKING_TITLE)));
    let _ = fs::create_dir_all(cfg.st_dir());
    let snippet: String = content.chars().take(8000).collect();
    let entry = format!("\n\n_{}_\n```\n{}\n```\n", today(), snippet);
    if path.exists() {
        if let Ok(mut existing) = fs::read_to_string(&path) {
            existing.push_str(&entry);
            // Rotate: past 200 KB keep only the newest 64 KB, cut at an entry boundary.
            if existing.len() > ROTATE_AT {
                let mut cut = existing.len() - ROTATE_KEEP;
                while !existing.is_char_boundary(cut) {
                    cut += 1;
                }
                let kept = match existing[cut..].find("\n\n_") {
                    Some(i) => &existing[cut + i..],
                    None => &existing[cut..],
                };
                existing = format!("[older working memory rotated out]{kept}");
            }
            let _ = fs::write(&path, existing);
            return WORKING_TITLE.to_string();
        }
    }
    let intro = "Auto-saved context trimmed to keep the window small. Read only if you need an earlier tool output.";
    write_note(cfg, WORKING_TITLE, &format!("{intro}{entry}"), "working", None, WORKING_CAT, "", Some(&path));
    WORKING_TITLE.to_string()
}

// ---------- tool ops ----------
pub fn t_list(cfg: &Config) -> String {
    let notes = all_notes(cfg);
    if notes.is_empty() {
        return "No memories saved yet.".into();
    }
    let mut lines = vec![format!("{} memories:", notes.len())];
    for n in &notes {
        let cat = if n.category.is_empty() { String::new() } else { format!(" ({})", n.category) };
        let desc = if n.description.is_empty() { String::new() } else { format!(" — {}", n.description) };
        lines.push(format!("- [[{}]]{cat}{desc}", n.title));
    }
    lines.join("\n")
}

pub fn t_read(cfg: &Config, title: &str) -> String {
    match find(cfg, title) {
        Some(n) => n.text,
        None => format!("No memory titled '{title}'. Use memory_list to see what exists."),
    }
}

pub fn t_search(cfg: &Config, query: &str) -> String {
    let hits = search_notes(cfg, query, 6);
    if hits.is_empty() {
        return format!("No memories match '{query}'. (memory_list shows everything.)");
    }
    let mut out = Vec::new();
    for n in hits {
        let cat = if n.category.is_empty() { String::new() } else { format!("  ({})", n.category) };
        out.push(format!("## [[{}]]{cat}", n.title));
        let mut snips = 0;
        let ql = query.to_lowercase();
        for line in n.body.lines() {
            if line.to_lowercase().contains(&ql) && snips < 3 {
                out.push(format!("  {}", line.trim()));
                snips += 1;
            }
        }
        if snips == 0 && !n.description.is_empty() {
            out.push(format!("  {}", n.description));
        }
    }
    out.join("\n")
}

pub fn t_save(cfg: &Config, title: &str, content: &str, category: &str, related: &str, tags: &str) -> String {
    if let Some((m, kind)) = find_similar(cfg, title, content) {
        let use_tags = if tags.is_empty() { m.tags.as_str() } else { tags };
        let use_cat = if category.is_empty() { m.category.as_str() } else { category };
        write_note(cfg, &m.title, content, use_tags, Some(&m.created), use_cat, related, Some(&m.path));
        write_index(cfg);
        if kind == "exact" {
            return format!("Updated '{}'.", m.title);
        }
        return format!(
            "Reused existing memory '{}' (your '{title}' is the same topic) — updated it instead of making a duplicate.",
            m.title
        );
    }
    write_note(cfg, title, content, tags, None, category, related, None);
    write_index(cfg);
    format!("Saved '{title}'.")
}

pub fn t_append(cfg: &Config, title: &str, content: &str) -> String {
    if let Some(n) = find(cfg, title) {
        let stamp = format!("\n\n_{}_\n{}\n", today(), content.trim());
        if let Ok(mut existing) = fs::read_to_string(&n.path) {
            existing.push_str(&stamp);
            let _ = fs::write(&n.path, existing);
        }
        write_index(cfg);
        return format!("Appended to '{title}'.");
    }
    write_note(cfg, title, content, "", None, "", "", None);
    write_index(cfg);
    format!("No existing memory '{title}' — created it.")
}

pub fn t_delete(cfg: &Config, title: &str) -> String {
    match find(cfg, title) {
        Some(n) => {
            let _ = fs::remove_file(&n.path);
            write_index(cfg);
            format!("Deleted '{title}'.")
        }
        None => format!("No memory titled '{title}'."),
    }
}

// ---------- maps ----------
fn grouped(notes: &[Note]) -> Vec<(String, Vec<&Note>)> {
    use std::collections::BTreeMap;
    let mut groups: BTreeMap<String, Vec<&Note>> = BTreeMap::new();
    for n in notes {
        let cat = if n.category.is_empty() { "Uncategorized".to_string() } else { n.category.clone() };
        groups.entry(cat).or_default().push(n);
    }
    let mut v: Vec<(String, Vec<&Note>)> = groups.into_iter().collect();
    v.sort_by_key(|(c, _)| (c == "Uncategorized", c.to_lowercase()));
    for (_, ns) in &mut v {
        ns.sort_by_key(|n| n.title.to_lowercase());
    }
    v
}

pub fn write_index(cfg: &Config) {
    let notes = all_notes(cfg);
    // rich hub (Obsidian + graph)
    let mut hub = String::new();
    hub.push_str("---\ntags: [diet-memory, hub]\n");
    hub.push_str(&format!("updated: {}\n---\n\n", today()));
    hub.push_str(&format!("# {HUB_TITLE}\n\n"));
    hub.push_str("Memories saved by diet. The graph centers on this note: every memory links back here and into its category.\n\n");
    if notes.is_empty() {
        hub.push_str("_(No memories saved yet.)_\n");
    } else {
        for (cat, ns) in grouped(&notes) {
            hub.push_str(&format!("## [[{}]]\n", category_title(&cat)));
            for n in ns {
                let d = if n.description.is_empty() { String::new() } else { format!(" — {}", n.description) };
                hub.push_str(&format!("- [[{}]]{d}\n", n.title));
            }
            hub.push('\n');
        }
    }
    let _ = fs::create_dir_all(cfg.mem_dir());
    let _ = fs::write(cfg.mem_dir().join(format!("{HUB_TITLE}.txt")), hub);

    // Obsidian graph nodes for categories make the map navigable by topic.
    let mut active_categories = Vec::new();
    for (category, category_notes) in grouped(&notes) {
        let title = category_title(&category);
        let path = cfg.mem_dir().join(format!("{}.txt", fname(&title)));
        active_categories.push(path.clone());
        let mut page = format!(
            "---\ntags: [diet-memory, category]\ndiet-generated-category: true\n---\n\n# {title}\n\nNotes filed under **{category}**.\n\n"
        );
        for note in category_notes {
            page.push_str(&format!("- [[{}]]\n", note.title));
        }
        page.push_str(&format!("\nPart of [[{HUB_TITLE}]]\n"));
        let _ = fs::write(path, page);
    }
    if let Ok(entries) = fs::read_dir(cfg.mem_dir()) {
        for entry in entries.flatten() {
            let path = entry.path();
            let is_category = path.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with("Category - ") && n.ends_with(".txt")).unwrap_or(false);
            if is_category && !active_categories.contains(&path) {
                let generated = fs::read_to_string(&path).map(|s| s.contains("diet-generated-category: true")).unwrap_or(false);
                if generated { let _ = fs::remove_file(path); }
            }
        }
    }

    // lean catalog (loaded into context)
    let mut cat = String::new();
    cat.push_str("# Saved memories (titles only)\n\n");
    cat.push_str("You have long-term memory. These are the note titles you've saved — the content is NOT loaded. For the current task, call `memory_search` (or `memory_read` by title) to pull only the one or two that are relevant. Don't load them all.\n\n");
    if notes.is_empty() {
        cat.push_str("_(none yet)_\n");
    } else {
        for (c, ns) in grouped(&notes) {
            cat.push_str(&format!("## {c}\n"));
            for n in ns {
                cat.push_str(&format!("- {}\n", n.title));
            }
            cat.push('\n');
        }
    }
    let _ = fs::write(cfg.share.join("catalog.txt"), cat);
}

#[cfg(test)]
mod rotate_tests {
    use super::*;

    #[test]
    fn working_log_rotates_past_threshold_and_keeps_newest() {
        let dir = std::env::temp_dir().join("diet_rotate_test");
        let _ = fs::remove_dir_all(&dir);
        let cfg = Config { api: String::new(), model: String::new(), vault: dir.clone(), share: dir.clone(), model_file: String::new(), ctx: 27648 };
        let big = "x".repeat(7000);
        for i in 0..60 {
            offload_working(&cfg, &format!("entry {i} {big}"));
        }
        let text = fs::read_to_string(cfg.st_dir().join(format!("{}.txt", fname(WORKING_TITLE)))).unwrap();
        assert!(text.len() <= ROTATE_AT + 8000, "log grew to {}", text.len());
        assert!(text.contains("entry 59"));
        assert!(!text.contains("entry 0 "));
    }
}
