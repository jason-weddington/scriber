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

    #[test]
    fn reserve_partial_creates_exclusive_siblings_and_leaves_collisions_untouched() {
        let tmp = TempDir::new().unwrap();
        let d1 = DataDir::new(tmp.path().to_path_buf());
        let d2 = DataDir::new(tmp.path().to_path_buf());

        // Reserving creates parent directories and an empty exclusive sibling file.
        let p1 = d1
            .reserve_partial("models/m.bin")
            .unwrap()
            .expect("first reservation succeeds");
        assert!(
            p1.starts_with("models/m.bin.part."),
            "sibling partial stays beside target: {p1}"
        );
        assert_eq!(d1.read(&p1).unwrap(), b"", "new reservation starts empty");
        d1.append(&p1, b"writer-1-bytes").unwrap();

        // Sequential reservation on the same DataDir yields a distinct sibling.
        let p2 = d1
            .reserve_partial("models/m.bin")
            .unwrap()
            .expect("second reservation on same DataDir succeeds");
        assert_ne!(p2, p1, "distinct siblings");
        assert_eq!(
            d1.read(&p1).unwrap(),
            b"writer-1-bytes",
            "first partial untouched"
        );

        // An independent DataDir sharing the same folder collides on the first
        // sequence slot, reports Ok(None) without modifying the existing file,
        // and succeeds on subsequent calls once it reaches a free slot.
        assert_eq!(
            d2.reserve_partial("models/m.bin").unwrap(),
            None,
            "collision on p1 returns Ok(None)"
        );
        assert_eq!(
            d1.read(&p1).unwrap(),
            b"writer-1-bytes",
            "collision never touches existing partial"
        );
        assert_eq!(
            d2.reserve_partial("models/m.bin").unwrap(),
            None,
            "collision on p2 returns Ok(None)"
        );
        let p3 = d2
            .reserve_partial("models/m.bin")
            .unwrap()
            .expect("free slot succeeds");
        assert_ne!(p3, p1, "distinct from p1");
        assert_ne!(p3, p2, "distinct from p2");

        // Absolute targets reserve siblings in the target's own folder.
        let elsewhere = TempDir::new().unwrap();
        let abs_target = elsewhere.path().join("shared/model.gguf");
        let abs_partial = d1
            .reserve_partial(abs_target.to_str().unwrap())
            .unwrap()
            .expect("absolute target reservation succeeds");
        assert!(
            std::path::Path::new(&abs_partial).is_file(),
            "absolute sibling partial exists on disk"
        );
        assert_eq!(
            std::path::Path::new(&abs_partial).parent(),
            abs_target.parent(),
            "absolute sibling partial shares the target's directory"
        );

        // Non-AlreadyExists errors from open (NUL byte in filename) and from
        // create_dir_all (file blocking parent directory) surface as Err.
        assert!(
            d1.reserve_partial("models/bad\0name").is_err(),
            "invalid filename surfaces open error"
        );
        d1.write("blocked", b"not-a-dir").unwrap();
        assert!(
            d1.reserve_partial("blocked/model.bin").is_err(),
            "file where parent dir belongs surfaces create_dir_all error"
        );
    }

    #[test]
    fn data_dir_sync_flushes_files_and_directories_and_rejects_missing_paths() {
        let tmp = TempDir::new().unwrap();
        let d = DataDir::new(tmp.path().to_path_buf());
        d.write("library/20261026-140309/entry.json", b"{}")
            .unwrap();
        assert!(
            d.sync("library/20261026-140309/entry.json").is_ok(),
            "sync succeeds on an existing file"
        );
        assert!(
            d.sync("library/20261026-140309").is_ok(),
            "sync succeeds on an existing subdirectory"
        );
        assert!(
            d.sync("").is_ok(),
            "sync succeeds on the data root directory"
        );
        assert!(
            d.sync(tmp.path().to_str().unwrap()).is_ok(),
            "sync succeeds on an absolute existing directory"
        );
        assert!(
            d.sync("library/20261026-140309/missing.json").is_err(),
            "sync fails on a missing file"
        );
        assert!(
            d.sync("missing-dir").is_err(),
            "sync fails on a missing directory"
        );
    }
}
