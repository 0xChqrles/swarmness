//! The images that the owner puts among their words: what is taken, and what is kept with the goal.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use hx_bench::goal::{open_goal, Opened};
use hx_bench::images::{dropped, file_of, keep, last, Image, Images, IMAGE_MAX_BYTES};
use hx_bench::records::open_verified_ledger;
use hx_core::keeper::talk;
use tempfile::TempDir;

fn image(kind: &str, words: &str) -> Image {
    let bytes = Arc::new(words.as_bytes().to_vec());
    let kind = kind.to_string();
    Image { kind, bytes }
}

fn read(home: &Path, name: &str) -> String {
    fs::read_to_string(home.join("images").join(name)).unwrap()
}

#[test]
fn only_what_the_words_name_is_kept_and_the_numbers_go_on() {
    let dir = TempDir::new().unwrap();
    let home = dir.path();
    let two = Images::from([(1, image("png", "one")), (2, image("jpg", "two"))]);
    let (text, made) = keep(home, "Like [image 2], not [image 7].", &two).unwrap();
    assert_eq!(text, "Like [image 2], not [image 7].");
    assert_eq!(made, [home.join("images/2.jpg")]);
    assert_eq!((last(home), read(home, "2.jpg").as_str()), (2, "two"));
    assert_eq!(fs::read_dir(home.join("images")).unwrap().count(), 1);

    // Another window has taken the numbers 3 and 4 meanwhile.
    for name in ["3.png", "4.png"] {
        fs::write(home.join("images").join(name), "theirs").unwrap();
    }
    let more = Images::from([(3, image("gif", "three")), (5, image("webp", "five"))]);
    let words = "[image 5], [image 3] and [image 3] after [image 2] [image x] [image";
    let (text, _) = keep(home, words, &more).unwrap();
    let said = "[image 6], [image 5] and [image 5] after [image 2] [image x] [image";
    assert_eq!(text, said);
    assert_eq!(read(home, "3.png"), "theirs");
    assert_eq!(read(home, "5.gif"), "three");
    assert_eq!(read(home, "6.webp"), "five");

    let file = |words: &str| file_of(home, [words]);
    assert_eq!(file("As in [image 6]."), Some(home.join("images/6.webp")));
    assert_eq!(file("As in [image 9]."), None);
}

#[test]
fn a_goal_begins_with_the_images_of_its_words() {
    let dir = TempDir::new().unwrap();
    let [root, project] = ["root", "project"].map(|name| dir.path().join(name));
    fs::create_dir(&root).unwrap();
    let images = Images::from([(1, image("png", "one")), (2, image("png", "two"))]);
    for (name, opened) in [("a", Opened::Started), ("b", Opened::Draft)] {
        let project = project.join(name);
        fs::create_dir_all(&project).unwrap();
        let home = open_goal(&root, &project, "Build [image 1]", &images, opened).unwrap();
        let said = talk(&open_verified_ledger(&home).unwrap().ledger).unwrap();
        assert_eq!(said.goal, "Build [image 1]");
        assert_eq!((last(&home), read(&home, "1.png").as_str()), (1, "one"));
    }
}

#[test]
fn a_file_that_is_dropped_is_an_image_when_its_path_is_all_there_is() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("it's a \"shot\" (1).PNG");
    fs::write(&file, "one").unwrap();
    fs::write(dir.path().join("notes.txt"), "text").unwrap();
    let path = file.to_str().unwrap();
    let quoted = format!("'{}'", path.replace('\'', "'\\''"));
    let doubled = format!("\"{}\"", path.replace('"', "\\\""));
    let mut escaped = String::new();
    for c in path.chars() {
        if " '\"()".contains(c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    for paste in [path, &quoted, &doubled, &escaped, &format!("{escaped} ")] {
        let taken = dropped(paste).expect(paste).unwrap();
        assert_eq!(taken, image("png", "one"), "{paste}");
    }

    let folder = dir.path().display();
    for text in [
        "".to_string(),
        "shot.png".to_string(),
        format!("See {path}"),
        format!("{path}\nand more"),
        format!("{path} {path}"),
        format!("{folder}/notes.txt"),
        format!("{folder}/gone.png"),
    ] {
        assert!(dropped(&text).is_none(), "{text}");
    }

    // A file with nothing in it takes no room on the disk, whatever its length.
    let large = dir.path().join("large.png");
    let length = |n| fs::File::create(&large).unwrap().set_len(n).unwrap();
    length(IMAGE_MAX_BYTES + 1);
    assert!(dropped(large.to_str().unwrap()).unwrap().is_err());
    length(IMAGE_MAX_BYTES);
    assert!(dropped(large.to_str().unwrap()).unwrap().is_ok());
}
