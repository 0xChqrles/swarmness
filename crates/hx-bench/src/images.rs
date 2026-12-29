//! The images among the owner's words. In a text each is `[image 3]`, and in the home of the goal it
//! is the file `images/3.png`. The words alone are on record: the number leads to the file.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Read};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::common::{atomic_write_bytes, Result};

/// The largest image that is taken. PROPOSED.
pub const IMAGE_MAX_BYTES: u64 = 20 * 1024 * 1024;
/// What an image can be, by the name of its file.
const KINDS: [&str; 5] = ["png", "jpg", "jpeg", "gif", "webp"];

const FOLDER: &str = "images";
const BEFORE: &str = "[image ";

/// An image that is not sent yet. It is held here and in no file, so nothing of it is left behind.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub kind: String,
    pub bytes: Arc<Vec<u8>>,
}

impl Image {
    /// Unless it is too large.
    pub fn new(kind: String, bytes: Vec<u8>) -> io::Result<Self> {
        if bytes.len() as u64 > IMAGE_MAX_BYTES {
            let most = IMAGE_MAX_BYTES / 1024 / 1024;
            return Err(io::Error::other(format!("it is larger than {most} MB")));
        }
        let bytes = Arc::new(bytes);
        Ok(Self { kind, bytes })
    }
}

/// By the number that each has in the text.
pub type Images = BTreeMap<u32, Image>;

/// What stands in the text for an image.
pub fn name_of(n: u32) -> String {
    format!("{BEFORE}{n}]")
}

fn places(text: &str) -> impl Iterator<Item = (Range<usize>, u32)> + '_ {
    text.match_indices(BEFORE).filter_map(|(at, _)| {
        let from = at + BEFORE.len();
        let to = from + text[from..].find(']')?;
        Some((at..to + 1, text[from..to].parse().ok()?))
    })
}

/// The numbers of the images that a text names.
pub fn named(text: &str) -> impl Iterator<Item = u32> + '_ {
    places(text).map(|(_, n)| n)
}

/// The kind of image that a file is by its name, if hx takes it.
pub fn kind_of(file: &Path) -> Option<String> {
    let kind = file.extension()?.to_str()?.to_lowercase();
    KINDS.contains(&kind.as_str()).then_some(kind)
}

/// The names of the images of a goal, by their numbers.
fn files(home: &Path) -> BTreeMap<u32, String> {
    let all = fs::read_dir(home.join(FOLDER)).into_iter().flatten();
    let names = all.filter_map(|entry| entry.ok()?.file_name().into_string().ok());
    let numbered = names.filter_map(|name| Some((name.split_once('.')?.0.parse().ok()?, name)));
    numbered.collect()
}

/// The highest number that an image of this goal has, 0 without any.
pub fn last(home: &Path) -> u32 {
    files(home).keys().next_back().copied().unwrap_or(0)
}

/// Keeps those of `images` that the text names with the goal. Returns the text to put on record, and
/// the new files. An image has another number there only when its own was taken meanwhile.
pub fn keep(home: &Path, text: &str, images: &Images) -> Result<(String, Vec<PathBuf>)> {
    let mut numbers = BTreeMap::new();
    let mut made = Vec::new();
    for (n, image) in images {
        if !named(text).any(|named| named == *n) {
            continue;
        }
        let number = match files(home).contains_key(n) {
            true => last(home) + 1,
            false => *n,
        };
        let file = home.join(FOLDER).join(format!("{number}.{}", image.kind));
        if let Err(e) = atomic_write_bytes(&file, &image.bytes) {
            forget(&made);
            return Err(e);
        }
        made.push(file);
        numbers.insert(*n, number);
    }
    let (mut kept, mut from) = (String::new(), 0);
    for (place, n) in places(text) {
        if let Some(number) = numbers.get(&n) {
            kept += &text[from..place.start];
            kept += &name_of(*number);
            from = place.end;
        }
    }
    Ok((kept + &text[from..], made))
}

/// Takes back what [`keep`] has made: the words did not arrive.
pub fn forget(made: &[PathBuf]) {
    for file in made {
        let _ = fs::remove_file(file);
    }
}

/// The file of the last image that these words name, of those that are there.
pub fn file_of<'a>(home: &Path, words: impl IntoIterator<Item = &'a str>) -> Option<PathBuf> {
    let there = files(home);
    let its = words.into_iter().flat_map(named);
    let file = its.filter_map(|n| there.get(&n)).last()?;
    Some(home.join(FOLDER).join(file))
}

/// The image that a paste is the path of, as a terminal gives a file that is dropped on it: whole,
/// in quotes or with backslashes. `None`: it is any other text. An error: it is one, and why it is
/// not taken.
pub fn dropped(paste: &str) -> Option<io::Result<Image>> {
    let paste = paste.trim();
    // Any other text asks nothing of the disk.
    if !paste.starts_with(['/', '\'', '"']) || paste.contains('\n') {
        return None;
    }
    let ways = [paste.to_string(), unquoted(paste)].map(PathBuf::from);
    let is_image = |file: &&PathBuf| file.is_absolute() && kind_of(file).is_some();
    let file = ways.iter().filter(is_image).find(|file| file.is_file())?;
    Some(read(file, kind_of(file)?))
}

/// Of a file that is too large no more is read than shows it.
fn read(file: &Path, kind: String) -> io::Result<Image> {
    let mut bytes = Vec::new();
    let file = fs::File::open(file)?;
    file.take(IMAGE_MAX_BYTES + 1).read_to_end(&mut bytes)?;
    Image::new(kind, bytes)
}

/// A word as a shell would read it.
fn unquoted(word: &str) -> String {
    let mut plain = String::new();
    let mut quote = None;
    let mut chars = word.chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (None, '\'' | '"') => quote = Some(c),
            (Some(q), _) if q == c => quote = None,
            (None | Some('"'), '\\') => plain.extend(chars.next()),
            _ => plain.push(c),
        }
    }
    plain
}
