use std::os::unix::fs::symlink;

use rustix::fs::{CWD, Mode, mkfifoat};
use tempfile::tempdir;

use super::*;

fn load<T>(path: &Path, prepare: impl FnOnce(Table) -> io::Result<T>) -> io::Result<T> {
    let (result, inputs) = super::load(path, prepare)?;
    for check in [Input::verify_bytes, Input::verify_path] {
        inputs.iter().try_for_each(check)?;
    }
    Ok(result)
}

#[test]
fn declaring_directory_and_order_determine_every_layer() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("profile");
    let sub = dir.path().join("sub");
    fs::create_dir(&sub).unwrap();
    fs::write(
        sub.join("base"),
        "version=1\n[scene.window]\nopacity=128\nring=1\nradius=5\nshadow=1",
    )
    .unwrap();
    fs::write(
        sub.join("first"),
        "version=1\ninclude=['base']\nscene.window.opacity=160\nscene.window.shadow=2\n[[keyboard.\
         bindings]]\ncode=21\naction='close'",
    )
    .unwrap();
    let last = dir.path().join("last");
    fs::write(
        &last,
        "version=1\nscene.window.opacity=180\nscene.window.ring=3",
    )
    .unwrap();
    fs::write(
        &root,
        format!(
            "version=1\ninclude=['sub/first','{}']\nscene.window.ring=4\nkeyboard.bindings=[]",
            last.display()
        ),
    )
    .unwrap();
    let expected: Table = toml::from_str(
        "version=1\nkeyboard.bindings=[]\n[scene.window]\nopacity=180\nring=4\nradius=5\nshadow=2",
    )
    .unwrap();
    assert_eq!(load(&root, Ok).unwrap(), expected);
}

#[test]
fn invalid_documents_cannot_be_masked_by_the_parent() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("profile");
    let child = dir.path().join("child");
    fs::write(&root, "version=1\ninclude=['child']\nscene.window.ring=4").unwrap();
    assert_eq!(load(&root, Ok).unwrap_err().kind(), io::ErrorKind::NotFound);
    for source in [
        "scene.window.ring=1",
        "version=2",
        "version=1.0",
        "version=1\nscene.window=1",
        "version=1\n[scene.window.ring]",
        "version=1\ninclude='base'",
        "version=1\ninclude=[2]",
        "version=1\ninclude=['   ']",
        "version=1\nscene.window.ring=",
    ] {
        fs::write(&child, source).unwrap();
        assert_eq!(
            load(&root, Ok).unwrap_err().kind(),
            io::ErrorKind::InvalidData,
            "{source}"
        );
    }
}

#[test]
fn only_regular_files_can_supply_layers() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("profile");
    let fifo = dir.path().join("fifo");
    mkfifoat(CWD, &fifo, Mode::RUSR | Mode::WUSR).unwrap();
    // Keep a peer open so a regression in the open flags cannot hang the suite.
    let _peer = File::options().read(true).write(true).open(&fifo).unwrap();
    for name in [".", "fifo"] {
        fs::write(&root, format!("version=1\ninclude=['{name}']")).unwrap();
        let error = load(&root, Ok).unwrap_err();
        assert!(error.to_string().contains("regular config file"), "{error}");
    }
}

#[test]
fn alias_cycles_fail_before_the_depth_limit() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("root");
    fs::write(&root, "version=1\ninclude=['child']").unwrap();
    fs::hard_link(&root, dir.path().join("hard")).unwrap();
    symlink(&root, dir.path().join("soft")).unwrap();
    for alias in ["hard", "soft"] {
        fs::write(
            dir.path().join("child"),
            format!("version=1\ninclude=['{alias}']"),
        )
        .unwrap();
        let error = load(&root, Ok).unwrap_err();
        assert!(error.to_string().contains("cycle"), "{error}");
    }
}

#[test]
fn shared_leaves_reapply_and_count_against_the_visit_limit() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("profile");
    fs::write(dir.path().join("base"), "version=1\ntouchpad.tap=true").unwrap();
    let branch = dir.path().join("branch");
    fs::write(&branch, "version=1\ninclude=['base']\ntouchpad.tap=false").unwrap();
    for visits in [29, 30] {
        let includes = "'base',".repeat(visits);
        fs::write(&root, format!("version=1\ninclude=['branch',{includes}]")).unwrap();
        let result = load(&root, Ok);
        if visits == 29 {
            assert_eq!(result.unwrap()["touchpad"]["tap"].as_bool(), Some(true));
        } else {
            assert!(result.is_err());
        }
    }
}

#[test]
fn nesting_counts_the_root() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("1");
    for index in 1..8 {
        let path = dir.path().join(index.to_string());
        fs::write(path, format!("version=1\ninclude=['{}']", index + 1)).unwrap();
    }
    let leaf = dir.path().join("8");
    fs::write(&leaf, "version=1\ntouchpad.tap=true").unwrap();
    assert_eq!(
        load(&root, Ok).unwrap()["touchpad"]["tap"].as_bool(),
        Some(true)
    );
    fs::write(&leaf, "version=1\ninclude=['9']").unwrap();
    fs::write(dir.path().join("9"), "version=1").unwrap();
    assert!(load(&root, Ok).is_err());
}

#[test]
fn individual_and_aggregate_byte_limits_are_independent() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("profile");
    let base = dir.path().join("base");
    let padded = |source: &str, size: usize| {
        let mut bytes = vec![b' '; size];
        bytes[..source.len()].copy_from_slice(source.as_bytes());
        bytes
    };
    let limit = 64 * 1024;
    fs::write(&base, padded("version=1\ntouchpad.tap=true", limit + 1)).unwrap();
    fs::write(&root, "version=1\ninclude=['base']").unwrap();
    assert!(load(&root, Ok).is_err());
    fs::write(&base, padded("version=1\ntouchpad.tap=true", limit)).unwrap();
    let extra = dir.path().join("extra");
    let source = "version=1\ninclude=['base','base','base','extra']";
    fs::write(&root, source).unwrap();
    fs::write(&extra, padded("version=1", limit - source.len())).unwrap();
    assert_eq!(
        load(&root, Ok).unwrap()["touchpad"]["tap"].as_bool(),
        Some(true)
    );
    fs::write(&extra, padded("version=1", limit - source.len() + 1)).unwrap();
    assert!(load(&root, Ok).is_err());
}

#[test]
fn admission_pins_the_link_target_before_reading() {
    let dir = tempdir().unwrap();
    let link = dir.path().join("current");
    fs::write(dir.path().join("first"), b"first").unwrap();
    fs::write(dir.path().join("other"), b"other").unwrap();
    symlink("first", &link).unwrap();
    let input = Input::read(link.clone(), |before| {
        assert!(before.is_file());
        fs::remove_file(&link)?;
        symlink("other", &link)
    })
    .unwrap();
    assert_eq!(input.bytes, b"first");
    assert_eq!(
        input.verify_path().unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
}

#[test]
fn redirecting_an_include_does_not_change_the_open_file() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("profile");
    let link = dir.path().join("current");
    fs::write(&root, "version=1\ninclude=['current']").unwrap();
    for name in ["first", "second"] {
        fs::write(dir.path().join(name), "version=1\ntouchpad.tap=true").unwrap();
    }
    symlink("first", &link).unwrap();
    let redirected = load(&root, |_| {
        fs::remove_file(&link).unwrap();
        symlink("second", &link).unwrap();
        Ok(())
    });
    assert_eq!(redirected.unwrap_err().kind(), io::ErrorKind::InvalidData);
}

#[test]
fn preparation_cannot_publish_changed_or_replaced_sources() {
    let dir = tempdir().unwrap();
    let root = dir.path().join("profile");
    let base = dir.path().join("base");
    let next = dir.path().join("next");
    let source = "version=1\ninclude=['base','other']";
    fs::write(&root, source).unwrap();
    fs::write(&base, "version=1\nscene.window.ring=2").unwrap();
    fs::write(dir.path().join("other"), "version=1").unwrap();
    let changed = load(&root, |table| {
        assert_eq!(table["scene"]["window"]["ring"].as_integer(), Some(2));
        fs::write(&base, "version=1\nscene.window.ring=3").unwrap();
        Ok(())
    });
    assert_eq!(changed.unwrap_err().kind(), io::ErrorKind::InvalidData);
    for path in [&base, &root] {
        fs::copy(path, &next).unwrap();
        let replaced = load(&root, |_| {
            fs::rename(&next, path).unwrap();
            Ok(())
        });
        assert_eq!(replaced.unwrap_err().kind(), io::ErrorKind::InvalidData);
    }
}
