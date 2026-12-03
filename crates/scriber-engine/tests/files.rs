//! The data folder over a real temporary directory.

#[cfg(test)]
mod tests {
    use scriber_engine::DataDir;
    use scriber_engine::Files as _;
    use tempfile::TempDir;

    #[test]
    fn an_absolute_path_names_a_file_outside_the_folder() {
        let root = TempDir::new().unwrap();
        let elsewhere = TempDir::new().unwrap();
        let file = elsewhere.path().join("terms.txt");
        std::fs::write(&file, b"talos").unwrap();
        let d = DataDir::new(root.path().to_path_buf());
        assert_eq!(d.root(), root.path(), "root");
        assert_eq!(d.read(file.to_str().unwrap()).unwrap(), b"talos", "read");
    }

    #[test]
    fn the_data_folder_keeps_the_ports_promises() {
        let tmp = TempDir::new().unwrap();
        let d = DataDir::new(tmp.path().to_path_buf());
        d.write("a/b/c.txt", b"x").unwrap();
        assert_eq!(d.read("a/b/c.txt").unwrap(), b"x", "written, folders made");
        d.append("a/b/c.txt", b"y").unwrap();
        assert_eq!(d.read("a/b/c.txt").unwrap(), b"xy", "appended");
        assert!(
            d.append("missing.txt", b"z").is_err(),
            "append needs the file"
        );
        d.rename("a/b/c.txt", "a/d.txt").unwrap();
        assert_eq!(d.read("a/d.txt").unwrap(), b"xy", "renamed");
        assert!(d.read("a/b/c.txt").is_err(), "and gone from where it was");
        let mut names = d.list("a").unwrap();
        names.sort();
        assert_eq!(names, ["b", "d.txt"], "listed");
        d.remove("a/d.txt").unwrap();
        assert!(d.read("a/d.txt").is_err(), "removed");
        assert_eq!(d.list("new"), Ok(vec![]), "a missing folder lists empty");
        assert!(tmp.path().join("new").is_dir(), "and is made");
    }

    fn refuse(_path: &std::path::Path) -> Result<(), scriber_engine::PortError> {
        Err(scriber_engine::PortError("refused".to_string()))
    }

    fn remove(path: &std::path::Path) -> Result<(), scriber_engine::PortError> {
        std::fs::remove_dir_all(path).map_err(|e| scriber_engine::PortError(e.to_string()))
    }

    #[cfg(unix)]
    #[test]
    fn a_path_is_revealed_by_the_opener_given() {
        use std::os::unix::fs::PermissionsExt as _;
        let tmp = TempDir::new().unwrap();
        let bin = TempDir::new().unwrap();
        let log = bin.path().join("argv.txt");
        let open = bin.path().join("open");
        std::fs::write(
            &open,
            format!(
                "#!/bin/sh\nfor a in \"$@\"; do echo \"$a\"; done > '{}'\n",
                log.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&open, std::fs::Permissions::from_mode(0o755)).unwrap();
        let d = DataDir::with_trash(tmp.path().to_path_buf(), remove).with_opener(open);
        d.reveal("library/x").unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            format!("-R\n{}\n", tmp.path().join("library/x").display()),
            "the path in the data folder"
        );
        d.open_url("x-apple.systempreferences:pane").unwrap();
        assert_eq!(
            std::fs::read_to_string(&log).unwrap(),
            "x-apple.systempreferences:pane\n",
            "a URL as it is, outside the data folder"
        );
        let missing = DataDir::new(tmp.path().to_path_buf()).with_opener(bin.path().join("none"));
        assert!(missing.reveal("library/x").is_err(), "a missing opener");
    }

    #[test]
    fn a_folder_moves_in_one_step_and_never_replaces_anything() {
        let dir = TempDir::new().unwrap();
        let files = DataDir::with_trash(dir.path().to_path_buf(), refuse);
        files.write("library/a/entry.json", b"a").unwrap();
        files.write("library/b/entry.json", b"b").unwrap();
        files.move_folder("library/a", "library-trash/a").unwrap();
        assert_eq!(
            files.read("library-trash/a/entry.json").unwrap(),
            b"a",
            "moved whole, its new parent made"
        );
        assert!(
            !dir.path().join("library/a").exists(),
            "gone from where it was"
        );
        assert_eq!(
            files.move_folder("library/a", "library/c"),
            Err(scriber_engine::PortError("no such folder".to_string())),
            "nothing to move"
        );
        files.write("library/file.txt", b"f").unwrap();
        assert_eq!(
            files.move_folder("library/file.txt", "library/d"),
            Err(scriber_engine::PortError("no such folder".to_string())),
            "a file is not a folder"
        );
        assert_eq!(
            files.move_folder("library-trash/a", "library/b"),
            Err(scriber_engine::PortError(
                "something is already there".to_string()
            )),
            "an existing folder"
        );
        std::fs::create_dir_all(dir.path().join("library/empty")).unwrap();
        assert_eq!(
            files.move_folder("library-trash/a", "library/empty"),
            Err(scriber_engine::PortError(
                "something is already there".to_string()
            )),
            "even an empty one, which a rename would replace"
        );
        assert_eq!(
            files.move_folder("library-trash/a", "library/file.txt"),
            Err(scriber_engine::PortError(
                "something is already there".to_string()
            )),
            "a file"
        );
        assert_eq!(files.read("library/b/entry.json").unwrap(), b"b", "kept");
        assert_eq!(
            files.read("library-trash/a/entry.json").unwrap(),
            b"a",
            "not moved"
        );
        files.write("blocker", b"x").unwrap();
        assert!(
            files.move_folder("library-trash/a", "blocker/a").is_err(),
            "a parent that cannot be made"
        );
    }

    #[test]
    fn a_folder_is_trashed_by_the_trash_given() {
        let tmp = TempDir::new().unwrap();
        let d = DataDir::with_trash(tmp.path().to_path_buf(), remove);
        d.write("library/x/a.txt", b"x").unwrap();
        d.trash("library/x").unwrap();
        assert!(!tmp.path().join("library/x").exists(), "gone");
        assert!(d.trash("library/x").is_err(), "a missing folder is refused");
        d.write("library/y.txt", b"y").unwrap();
        assert!(d.trash("library/y.txt").is_err(), "a file is refused");
        assert!(tmp.path().join("library/y.txt").exists(), "and kept");
        d.write("library/z/a.txt", b"z").unwrap();
        let refusing = DataDir::with_trash(tmp.path().to_path_buf(), refuse);
        assert_eq!(
            refusing.trash("library/z"),
            Err(scriber_engine::PortError("refused".to_string())),
            "the Trash's refusal"
        );
        assert!(tmp.path().join("library/z/a.txt").exists(), "and kept");
    }
}
