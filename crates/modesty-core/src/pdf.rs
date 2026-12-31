//! The text of PDFs, so that `read_file` and `search_files` work on letters, receipts and leases.
//!
//! PDFs come from anywhere, and a broken one can bring down the program that reads it. The
//! reading therefore happens in a process of its own (`modesty pdf-text`). It gets the file on
//! standard input, opens nothing itself, and is stopped when it takes too long.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant, SystemTime};

use futures_util::StreamExt as _;
use pdf_extract::{Document, MediaBox, Object, ObjectId, OutputDev, OutputError, Transform};
use tokio::io::AsyncReadExt as _;

use crate::llama_engine::engine_guard_program;
use crate::tools_builtin::{glob_allows, should_skip_search_dir, LineMatcher};

/// The hidden command of the `modesty` program that runs [`run_pdf_text`].
pub const PDF_TEXT_COMMAND: &str = "pdf-text";

const MAX_PDF_BYTES: u64 = 100 * 1024 * 1024;
const MAX_TEXT_BYTES: u64 = 8 * 1024 * 1024;
/// A small file can unpack to many gigabytes.
const MAX_MEMORY_BYTES: u64 = 1024 * 1024 * 1024;
/// Drawings inside drawings are read by recursion.
const STACK_BYTES: usize = 64 * 1024 * 1024;
const READ_TIME: Duration = Duration::from_secs(20);

/// Ends every page in the output of the helper. The text itself has no control characters.
const PAGE_END: char = '\u{c}';
/// Stands for a page that could not be read.
const PAGE_FAILED: &str = "\u{15}";
const UNREADABLE: i32 = 2;
const LOCKED: i32 = 3;

const SEARCH_TIME: Duration = Duration::from_secs(15);
const WALK_TIME: Duration = Duration::from_secs(5);
const SEARCH_PARALLEL: usize = 4;
const MAX_DEPTH: usize = 8;
const MAX_HITS: usize = 60;
const MAX_HITS_PER_PDF: usize = 10;

/// Reads the PDF on standard input and writes the number of pages and then each page.
pub fn run_pdf_text() -> i32 {
    // Leave quietly: an abort would write a crash report on some systems.
    std::panic::set_hook(Box::new(|_| std::process::exit(UNREADABLE)));
    let until = Instant::now() + READ_TIME;
    let memory_before = peak_memory();
    let (done, finished) = std::sync::mpsc::channel();
    let started = std::thread::Builder::new()
        .stack_size(STACK_BYTES)
        .spawn(move || {
            let result = write_pages(io::stdin().lock(), io::stdout().lock());
            let _ = done.send(result.err().unwrap_or(0));
        });
    if started.is_err() {
        return UNREADABLE;
    }
    loop {
        match finished.recv_timeout(Duration::from_millis(20)) {
            Ok(code) => return code,
            Err(RecvTimeoutError::Timeout)
                if Instant::now() < until && peak_memory() - memory_before < MAX_MEMORY_BYTES => {}
            Err(_) => return UNREADABLE,
        }
    }
}

/// The most memory this process has had so far. It never shrinks. macOS does not enforce
/// `RLIMIT_AS`, so the helper looks for itself.
#[cfg(unix)]
fn peak_memory() -> u64 {
    // SAFETY: zeros are a valid `rusage`, and the call only writes into it.
    let usage = unsafe {
        let mut usage: libc::rusage = std::mem::zeroed();
        libc::getrusage(libc::RUSAGE_SELF, &mut usage);
        usage
    };
    let unit = if cfg!(target_os = "macos") { 1 } else { 1024 };
    u64::try_from(usage.ru_maxrss).unwrap_or(0) * unit
}

/// Not known on Windows. There only the time is limited.
#[cfg(not(unix))]
fn peak_memory() -> u64 {
    0
}

fn write_pages(input: impl Read, mut out: impl Write) -> Result<(), i32> {
    let mut pdf = Vec::new();
    input
        .take(MAX_PDF_BYTES)
        .read_to_end(&mut pdf)
        .map_err(|_| UNREADABLE)?;
    let mut doc = Document::load_mem(&pdf).map_err(|e| match e {
        pdf_extract::Error::Decryption(_) | pdf_extract::Error::InvalidPassword => LOCKED,
        _ => UNREADABLE,
    })?;
    if doc.is_encrypted() {
        // Many files are locked against changes only and open without a password.
        doc.decrypt("").map_err(|_| LOCKED)?;
    }
    let pages = doc.get_pages();
    if pages.is_empty() {
        // Some kinds of protection are not understood. Then nothing at all is found.
        let protected = doc.trailer.get(b"Encrypt").is_ok();
        return Err(if protected { LOCKED } else { UNREADABLE });
    }
    spell_out_widths(&mut doc);
    writeln!(out, "{}", pages.len()).map_err(|_| UNREADABLE)?;
    for (number, id) in pages {
        let mut letters = PageText::default();
        let read = pdf_extract::output_doc_page(&doc, &mut letters, number);
        let mut page = clean_page(&letters.text);
        page.push_str(&clean_page(&filled_in(&doc, id)));
        if page.is_empty() && read.is_err() {
            page.push_str(PAGE_FAILED);
        }
        page.push(PAGE_END);
        // At once, so that these pages are kept if a later one ends the process.
        out.write_all(page.as_bytes())
            .and_then(|()| out.flush())
            .map_err(|_| UNREADABLE)?;
    }
    Ok(())
}

/// Writes the widths of letters out one by one. `pdf-extract` 0.12 misreads the short form
/// (`first last width`), which Chrome and Google Docs use, and then tears words apart.
fn spell_out_widths(doc: &mut Document) {
    let mut fonts: Vec<(ObjectId, Vec<Object>)> = Vec::new();
    for (id, object) in &doc.objects {
        let Object::Dictionary(font) = object else {
            continue;
        };
        let Some(Object::Array(widths)) = font.get(b"W").ok().map(|w| follow(doc, w)) else {
            continue;
        };
        let mut spelled = Vec::with_capacity(widths.len());
        let mut rest = widths.as_slice();
        // Letters have at most two bytes.
        let mut left = 0x1_0000;
        while let [first, second, more @ ..] = rest {
            rest = more;
            let second = follow(doc, second);
            if matches!(second, Object::Array(_)) {
                spelled.extend([first.clone(), second.clone()]);
            } else if let (Ok(from), Ok(to), [width, more @ ..]) =
                (first.as_i64(), second.as_i64(), more)
            {
                rest = more;
                let count = to.saturating_sub(from).saturating_add(1).clamp(0, left);
                left -= count;
                let same = vec![width.clone(); usize::try_from(count).unwrap_or(0)];
                spelled.extend([first.clone(), Object::Array(same)]);
            }
        }
        fonts.push((*id, spelled));
    }
    for (id, widths) in fonts {
        if let Some(Object::Dictionary(font)) = doc.objects.get_mut(&id) {
            font.set("W", widths);
        }
    }
}

fn follow<'a>(doc: &'a Document, value: &'a Object) -> &'a Object {
    doc.dereference(value).map_or(value, |(_, object)| object)
}

/// What a person typed into the fields of a form or onto the page. It is not part of its text.
fn filled_in(doc: &Document, page: ObjectId) -> String {
    let mut text = String::new();
    let Some(Object::Array(notes)) = doc
        .get_dictionary(page)
        .ok()
        .and_then(|page| page.get(b"Annots").ok())
        .map(|notes| follow(doc, notes))
    else {
        return text;
    };
    for note in notes {
        let Object::Dictionary(note) = follow(doc, note) else {
            continue;
        };
        // The boxes of one field can share its name and value.
        let parent = match note.get(b"Parent").map(|parent| follow(doc, parent)) {
            Ok(Object::Dictionary(parent)) => Some(parent),
            _ => None,
        };
        let written = |key: &[u8]| {
            let value = note.get(key).ok();
            let value = value.or_else(|| parent.and_then(|parent| parent.get(key).ok()))?;
            let said = match follow(doc, value) {
                Object::Name(name) => String::from_utf8_lossy(name).into_owned(),
                other => pdf_extract::decode_text_string(other).ok()?,
            };
            Some(said.replace(['\r', '\n'], " ")).filter(|said| !said.trim().is_empty())
        };
        match note.get(b"Subtype").and_then(Object::as_name) {
            Ok(b"Widget") => {
                if let Some(value) = written(b"V").filter(|value| value != "Off") {
                    let name = written(b"TU").or_else(|| written(b"T"));
                    let name = name.unwrap_or_else(|| "unnamed".to_string());
                    text.push_str(&format!("[form field \"{name}\": {value}]\n"));
                }
            }
            Ok(b"FreeText") => {
                if let Some(value) = written(b"Contents") {
                    text.push_str(&value);
                    text.push('\n');
                }
            }
            _ => {}
        }
    }
    text
}

/// Puts the letters of a page into lines. A PDF only says where each letter stands.
#[derive(Default)]
struct PageText {
    text: String,
    /// Where the last letter ended, and its height.
    last: Option<(f64, f64, f64)>,
}

impl OutputDev for PageText {
    fn begin_page(
        &mut self,
        _number: u32,
        _media_box: &MediaBox,
        _art_box: Option<(f64, f64, f64, f64)>,
    ) -> Result<(), OutputError> {
        Ok(())
    }

    fn end_page(&mut self) -> Result<(), OutputError> {
        Ok(())
    }

    fn output_character(
        &mut self,
        at: &Transform,
        width: f64,
        _spacing: f64,
        font_size: f64,
        letter: &str,
    ) -> Result<(), OutputError> {
        // In heights of a letter.
        const NEW_LINE: f64 = 0.5;
        const SPACE: f64 = 0.15;
        // Arabic and Hebrew go back by a letter or two each time.
        const BACK: f64 = 4.0;
        let stretch = at.m11.hypot(at.m12);
        let height = at.m21.hypot(at.m22) * font_size.abs();
        if stretch == 0.0 || height == 0.0 {
            return Ok(());
        }
        // The direction of writing. A page can lie on its side.
        let (dx, dy) = (at.m11 / stretch, at.m12 / stretch);
        if let Some((x, y, last_height)) = self.last {
            let (right, up) = (at.m31 - x, at.m32 - y);
            let gap = (right * dx + up * dy) / height.max(last_height);
            let shift = (up * dx - right * dy) / height.max(last_height);
            if shift.abs() > NEW_LINE || gap < -BACK {
                self.text.push('\n');
            } else if gap > SPACE && !letter.starts_with(' ') && !self.text.ends_with(' ') {
                self.text.push(' ');
            }
        }
        self.text.push_str(letter);
        let end = width * font_size * stretch;
        self.last = Some((at.m31 + dx * end, at.m32 + dy * end, height));
        Ok(())
    }

    fn begin_word(&mut self) -> Result<(), OutputError> {
        Ok(())
    }

    fn end_word(&mut self) -> Result<(), OutputError> {
        Ok(())
    }

    fn end_line(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
}

/// Without control characters, blank lines and spaces at the end of a line.
fn clean_page(text: &str) -> String {
    let mut page = String::with_capacity(text.len());
    for line in text.lines() {
        let start = page.len();
        for letter in line.trim_end().chars() {
            match letter {
                // Joined letters would hide "find" and "office" from a search.
                'ﬀ' => page.push_str("ff"),
                'ﬁ' => page.push_str("fi"),
                'ﬂ' => page.push_str("fl"),
                'ﬃ' => page.push_str("ffi"),
                'ﬄ' => page.push_str("ffl"),
                '\t' | '\u{a0}' => page.push(' '),
                _ if letter.is_control() => {}
                _ => page.push(letter),
            }
        }
        if page[start..].trim().is_empty() {
            page.truncate(start);
        } else {
            page.push('\n');
        }
    }
    page
}

fn has_pdf_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// Told by the start of the file. Some programs write other things before the mark.
pub(crate) fn is_pdf(path: &Path) -> bool {
    const MARK: &[u8] = b"%PDF-";
    if !path.metadata().is_ok_and(|m| m.is_file()) {
        return false;
    }
    let mut head = Vec::with_capacity(1024);
    std::fs::File::open(path)
        .and_then(|f| f.take(1024).read_to_end(&mut head))
        .is_ok()
        && (head.starts_with(MARK)
            || (has_pdf_name(&path.to_string_lossy())
                && head.windows(MARK.len()).any(|w| w == MARK)))
}

/// The text of a PDF with a line in front of each page. Searching counts the same lines.
pub(crate) async fn read(path: &Path) -> io::Result<String> {
    let file = std::fs::File::open(path)?;
    if file.metadata()?.len() > MAX_PDF_BYTES {
        return Err(io::Error::other(format!(
            "this PDF is larger than {} MB",
            MAX_PDF_BYTES / (1024 * 1024)
        )));
    }
    let program = engine_guard_program()
        .ok_or_else(|| io::Error::other("only the modesty program can read PDFs"))?;
    let mut cmd = tokio::process::Command::new(program);
    cmd.arg(PDF_TEXT_COMMAND)
        .stdin(file)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .env_clear()
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        cmd.creation_flags(crate::llama_engine::CREATE_NO_WINDOW);
        // Windows does not start a program without it.
        if let Some(root) = std::env::var_os("SystemRoot") {
            cmd.env("SystemRoot", root);
        }
    }
    let mut child = cmd.spawn()?;
    let mut out = Vec::new();
    let reading = async {
        if let Some(stdout) = child.stdout.take() {
            stdout.take(MAX_TEXT_BYTES).read_to_end(&mut out).await?;
        }
        child.wait().await
    };
    let status = tokio::time::timeout(READ_TIME + Duration::from_secs(5), reading)
        .await
        .map_err(|_| io::Error::other("reading this PDF took too long"))??;
    if status.code() == Some(LOCKED) {
        return Err(io::Error::other(
            "this PDF is protected and does not open without a password, so its text cannot be read; ask for a copy without protection",
        ));
    }
    number_pages(&String::from_utf8_lossy(&out)).map_err(io::Error::other)
}

/// Turns the output of the helper into the text that Modesty reads.
fn number_pages(output: &str) -> Result<String, String> {
    let (total, pages) = output
        .split_once('\n')
        .and_then(|(total, pages)| Some((total.parse::<usize>().ok()?, pages)))
        .ok_or("this PDF is damaged or built in a way that cannot be read")?;
    let mut text = format!("[PDF, {total} page(s)]\n");
    let (mut read, mut with_text) = (0, 0);
    // What follows the last mark is a page that was cut off.
    for page in pages.split_inclusive(PAGE_END) {
        let Some(page) = page.strip_suffix(PAGE_END) else {
            break;
        };
        read += 1;
        text.push_str(&format!("[page {read} of {total}]\n"));
        match page {
            "" => text.push_str("[no text on this page; it may be a picture or a scan]\n"),
            PAGE_FAILED => text.push_str("[this page could not be read]\n"),
            _ => {
                with_text += 1;
                text.push_str(page);
            }
        }
    }
    if read < total {
        let first = read + 1;
        text.push_str(&format!("[page {first} to {total} could not be read]\n"));
    }
    if with_text > 0 {
        Ok(text)
    } else if read == total {
        Err(format!(
            "this PDF has {total} page(s) but no text, so it is probably a scan (pictures of paper), which cannot be read yet; say so and do not guess what it says"
        ))
    } else {
        Err("this PDF is built in a way that cannot be read".to_string())
    }
}

/// Lines in PDFs that match, as `path:line:text`, and notes about PDFs that were left out.
pub(crate) async fn search(
    root: PathBuf,
    matcher: &LineMatcher,
    glob: Option<String>,
) -> Vec<String> {
    if engine_guard_program().is_none() {
        return Vec::new();
    }
    let until = tokio::time::Instant::now() + SEARCH_TIME;
    let Ok((files, all_found)) =
        tokio::task::spawn_blocking(move || find_pdfs(&root, glob.as_deref())).await
    else {
        return Vec::new();
    };
    let total = files.len();
    let mut texts = futures_util::stream::iter(files)
        .map(|file| async move {
            let text = read(&file).await;
            (file, text)
        })
        .buffered(SEARCH_PARALLEL);
    let (mut hits, mut searched, mut without_text) = (Vec::new(), 0, Vec::new());
    while hits.len() < MAX_HITS {
        let Ok(Some((file, text))) = tokio::time::timeout_at(until, texts.next()).await else {
            break;
        };
        searched += 1;
        let shown = file.display();
        match text {
            Ok(text) => hits.extend(
                text.lines()
                    .enumerate()
                    .filter(|(_, line)| !line.starts_with("[page ") && matcher.matches(line))
                    .take(MAX_HITS_PER_PDF)
                    .map(|(i, line)| {
                        let clipped: String = line.chars().take(400).collect();
                        format!("{shown}:{}:{clipped}", i + 1)
                    }),
            ),
            Err(_) => without_text.push(shown.to_string()),
        }
    }
    if searched < total || !all_found {
        let more = if all_found { "" } else { " or more" };
        hits.push(format!(
            "[searched {searched} of {total}{more} PDFs, newest first; name a smaller folder or a glob to reach the others]"
        ));
    }
    if !without_text.is_empty() {
        let count = without_text.len();
        without_text.truncate(3);
        hits.push(format!(
            "[{count} PDF(s) have no text that can be searched (scanned, locked or damaged), such as {}]",
            without_text.join(", ")
        ));
    }
    hits
}

/// The newest first. The flag says whether there was time to look everywhere.
fn find_pdfs(root: &Path, glob: Option<&str>) -> (Vec<PathBuf>, bool) {
    let wanted = |name: &str| has_pdf_name(name) && glob.is_none_or(|g| glob_allows(g, name));
    if root.is_file() {
        let files = is_pdf(root).then(|| root.to_path_buf());
        return (files.into_iter().collect(), true);
    }
    let until = Instant::now() + WALK_TIME;
    let mut found = Vec::new();
    let mut all_found = true;
    let mut dirs = VecDeque::from([(root.to_path_buf(), 0)]);
    while let Some((dir, depth)) = dirs.pop_front() {
        if Instant::now() > until {
            all_found = false;
            break;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(kind) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if kind.is_dir() {
                if depth < MAX_DEPTH && !should_skip_search_dir(&name) {
                    dirs.push_back((entry.path(), depth + 1));
                }
            } else if kind.is_file() && wanted(&name) {
                let changed = entry.metadata().and_then(|m| m.modified());
                found.push((changed.unwrap_or(SystemTime::UNIX_EPOCH), entry.path()));
            }
        }
    }
    found.sort_by(|a, b| b.cmp(a));
    (found.into_iter().map(|(_, path)| path).collect(), all_found)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pdf_extract::Dictionary;

    fn output_of(name: &str) -> Result<String, i32> {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/pdf");
        let mut out = Vec::new();
        write_pages(std::fs::File::open(folder.join(name)).unwrap(), &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    #[test]
    fn a_lease_becomes_numbered_pages() {
        let text = number_pages(&output_of("lease.pdf").unwrap()).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(
            lines[..3],
            ["[PDF, 2 page(s)]", "[page 1 of 2]", "RESIDENTIAL LEASE"]
        );
        let second = lines.iter().position(|l| *l == "[page 2 of 2]").unwrap();
        assert!(
            lines[second + 1].starts_with("Notice. The tenant must give 60 days' written notice")
        );
        assert!(!text.contains("\n\n") && !text.contains(PAGE_END));
    }

    #[test]
    fn what_was_typed_into_a_form_is_part_of_the_text() {
        let text = output_of("form.pdf").unwrap();
        assert!(text.contains("[form field \"Tenant name\": Dana Example]\n"));
        assert!(text.contains("[form field \"Has a pet\": Yes]\n"));
        assert!(text.contains("\nMove in after May 4\n"));
        // Empty fields and boxes without a tick say nothing.
        assert!(!text.contains("\"Phone\"") && !text.contains("\"Smokes\""));
    }

    #[test]
    fn scans_and_protected_and_damaged_files_are_told_apart() {
        let scan = number_pages(&output_of("scan.pdf").unwrap()).unwrap_err();
        assert!(scan.contains("probably a scan"), "{scan}");
        assert_eq!(output_of("locked.pdf"), Err(LOCKED));
        assert!(output_of("no-changes.pdf")
            .unwrap()
            .contains("Hollis Hardware 164.77"));
        assert_eq!(
            write_pages(&b"%PDF-1.7\nnothing"[..], Vec::new()),
            Err(UNREADABLE)
        );
    }

    #[test]
    fn pages_that_are_missing_are_named() {
        let text = number_pages("4\nfirst\n\u{c}\u{15}\u{c}\u{c}cut o").unwrap();
        assert_eq!(
            text,
            "[PDF, 4 page(s)]\n[page 1 of 4]\nfirst\n[page 2 of 4]\n[this page could not be read]\n\
             [page 3 of 4]\n[no text on this page; it may be a picture or a scan]\n\
             [page 4 to 4 could not be read]\n"
        );
        // The helper ended before it wrote a page, or before it wrote anything.
        assert!(number_pages("3\n").unwrap_err().contains("cannot be read"));
        assert!(number_pages("").unwrap_err().contains("damaged"));
    }

    #[test]
    fn letters_and_spaces_are_cleaned() {
        assert_eq!(
            clean_page(" a\u{1}\u{a0}b  \n\n \t\no\u{fb03}ce \u{fb01}nd\n"),
            " a b\noffice find\n"
        );
    }

    #[test]
    fn ranges_of_widths_are_written_out() {
        let numbers = |list: &[i64]| Object::Array(list.iter().map(|n| (*n).into()).collect());
        let mut doc = Document::new();
        let mut font = Dictionary::new();
        let widths = vec![
            3.into(),
            numbers(&[500, 600]),
            10.into(),
            12.into(),
            250.into(),
        ];
        font.set("W", widths);
        let id = doc.add_object(font);
        // Not a list of widths: the line of a frame.
        let mut frame = Dictionary::new();
        frame.set("W", 1);
        let frame = doc.add_object(frame);
        spell_out_widths(&mut doc);
        assert_eq!(
            doc.get_dictionary(id).unwrap().get(b"W").unwrap(),
            &Object::Array(vec![
                3.into(),
                numbers(&[500, 600]),
                10.into(),
                numbers(&[250; 3])
            ])
        );
        assert_eq!(
            doc.get_dictionary(frame).unwrap().get(b"W").unwrap(),
            &1.into()
        );
    }

    #[test]
    fn a_pdf_is_known_by_its_start() {
        let dir = tempfile::tempdir().unwrap();
        let file = |name: &str, text: &str| {
            let path = dir.path().join(name);
            std::fs::write(&path, text).unwrap();
            path
        };
        assert!(is_pdf(&file("no-ending", "%PDF-1.7\n")));
        assert!(is_pdf(&file("mail.PDF", "\r\n%PDF-1.4\n")));
        assert!(!is_pdf(&file("reader.rs", "starts_with(b\"%PDF-\")")));
        assert!(!is_pdf(&file("notes.pdf", "only text")));
        assert!(!is_pdf(dir.path()) && !is_pdf(&dir.path().join("missing.pdf")));
    }

    #[test]
    fn the_newest_pdfs_come_first_and_skipped_folders_stay_out() {
        let dir = tempfile::tempdir().unwrap();
        let day = Duration::from_secs(86_400);
        for (name, age) in [
            ("old.pdf", 3),
            ("a/new.PDF", 1),
            ("a/b/mid.pdf", 2),
            ("target/x.pdf", 0),
            ("a.txt", 0),
        ] {
            let path = dir.path().join(name);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            let file = std::fs::File::create(&path).unwrap();
            file.set_modified(SystemTime::now() - day * age).unwrap();
        }
        let names = |glob: Option<&str>| -> Vec<String> {
            let (files, all_found) = find_pdfs(dir.path(), glob);
            assert!(all_found);
            let name = |p: &PathBuf| p.file_name().unwrap().to_string_lossy().into_owned();
            files.iter().map(name).collect()
        };
        assert_eq!(names(None), ["new.PDF", "mid.pdf", "old.pdf"]);
        assert_eq!(names(Some("**/*.{txt,pdf}")).len(), 3);
        assert_eq!(names(Some("m*")), ["mid.pdf"]);
        assert!(names(Some("*.rs")).is_empty());
    }
}
