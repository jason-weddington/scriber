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
