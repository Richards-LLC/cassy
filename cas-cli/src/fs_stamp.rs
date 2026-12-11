pub(crate) use cas_types::fs_stamp::{Stamp, listed, settled};

#[cfg(test)]
mod tests {
    use crate::config::read_cached_text;

    #[test]
    fn rereads_a_changed_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "a = 1\n").unwrap();
        assert_eq!(&*read_cached_text(&path).unwrap(), "a = 1\n");
        std::fs::write(&path, "a = 2\n").unwrap();
        assert_eq!(&*read_cached_text(&path).unwrap(), "a = 2\n", "same size, same clock tick");
        std::fs::remove_file(&path).unwrap();
        assert!(read_cached_text(&path).is_err());
    }
}
