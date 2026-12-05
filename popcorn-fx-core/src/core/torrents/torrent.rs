use async_trait::async_trait;
use derive_more::Display;
use downcast_rs::{impl_downcast, DowncastSync};
use fx_callback::Callback;
use fx_handle::Handle;
use log::{debug, trace};
use std::collections::BTreeMap;
use std::fmt::Debug;
use std::path::PathBuf;

use fx_torrent;
use fx_torrent::{FileStream, Metrics, PiecePriority, TorrentFlags};
pub use fx_torrent::{PieceIndex, TorrentEvent, TorrentState};

#[cfg(any(test, feature = "testing"))]
pub use mock::*;

/// A unique handle identifier of a [Torrent].
pub type TorrentHandle = Handle;

/// The torrent describes the meta-info of a shared file that can be queried over the network.
/// It allows for action such as downloading the shared file to the local system.
#[async_trait]
pub trait Torrent: Debug + DowncastSync + Callback<TorrentEvent> + Send + Sync {
    /// Get the unique identifier handle of the torrent.
    fn handle(&self) -> TorrentHandle;

    /// Get the files of the torrent.
    /// It might return an empty array if the metadata is unknown.
    async fn files(&self) -> Vec<fx_torrent::File>;

    /// Get the torrent file information by its name.
    ///
    /// # Arguments
    ///
    /// * `name` - The torrent filename.
    ///
    /// # Returns
    ///
    /// It returns the torrent file info for the given torrent filename if found, else [None].
    async fn file_by_name(&self, name: &str) -> Option<fx_torrent::File>;

    /// Get the largest file of the torrent.
    /// It returns [None] if the metadata is currently unknown of the torrent.
    async fn largest_file(&self) -> Option<fx_torrent::File>;

    /// Stream the given file from the torrent. It returns an error if the file stream couldn't be started.
    async fn stream(&self, file: &fx_torrent::File) -> fx_torrent::Result<FileStream>;

    /// Check if the given piece is downloaded, validated and written to storage.
    ///
    /// It returns true when the piece is present, else false.
    async fn has_piece(&self, piece: PieceIndex) -> bool;

    /// Prioritize the given piece indexes.
    async fn prioritize_pieces(&self, pieces: &[PieceIndex]);

    /// Returns the piece priorities of the torrent.
    async fn piece_priorities(&self) -> BTreeMap<PieceIndex, PiecePriority>;

    /// Update the download mode of the torrent to sequential.
    async fn sequential_mode(&self);

    /// Get the current state of the torrent.
    /// It returns an owned instance of the state.
    async fn state(&self) -> TorrentState;

    /// Get the torrent metrics statics.
    fn stats(&self) -> &Metrics;
}
impl_downcast!(sync Torrent);

#[async_trait]
impl Torrent for fx_torrent::Torrent {
    fn handle(&self) -> TorrentHandle {
        self.handle()
    }

    async fn files(&self) -> Vec<fx_torrent::File> {
        self.files().await
    }

    async fn file_by_name(&self, name: &str) -> Option<fx_torrent::File> {
        let normalized_name = normalize_filename(name);
        self.files()
            .await
            .into_iter()
            .find(|e| normalize_filename(e.filename()) == normalized_name)
    }

    async fn largest_file(&self) -> Option<fx_torrent::File> {
        let mut result: Option<fx_torrent::File> = None;

        for file in self.files().await {
            if let Some(current) = result.as_ref() {
                if current.len() < file.len() {
                    result = Some(file);
                }
            } else {
                result = Some(file);
            }
        }

        result
    }

    async fn stream(&self, file: &fx_torrent::File) -> fx_torrent::Result<FileStream> {
        self.stream(file).await
    }

    async fn has_piece(&self, piece: usize) -> bool {
        self.has_piece(&(piece as PieceIndex)).await
    }

    async fn prioritize_pieces(&self, pieces: &[PieceIndex]) {
        let priorities = pieces
            .iter()
            .map(|e| (*e, PiecePriority::High))
            .collect::<Vec<_>>();

        self.prioritize_pieces(priorities).await;
    }

    async fn piece_priorities(&self) -> BTreeMap<PieceIndex, PiecePriority> {
        self.piece_priorities().await
    }

    async fn sequential_mode(&self) {
        self.add_options(TorrentFlags::SequentialDownload).await
    }

    async fn state(&self) -> TorrentState {
        self.state().await
    }

    fn stats(&self) -> &Metrics {
        self.metrics()
    }
}

fn normalize_filename(filename: &str) -> String {
    filename
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .collect()
}

/// The torrent information
#[derive(Debug, Display, Clone, PartialEq)]
#[display(
    "handle: {}, info_hash: {}, name: {}, directory_name: {:?}, total_files: {}",
    handle,
    info_hash,
    name,
    directory_name,
    total_files
)]
pub struct TorrentInfo {
    /// The handle of the underlying torrent
    pub handle: TorrentHandle,
    /// The info hash of the torrent.
    pub info_hash: String,
    /// The uri of the torrent
    pub uri: String,
    /// The name of the torrent
    pub name: String,
    /// The torrent directory name in which the media files might reside.
    pub directory_name: Option<String>,
    /// The total number of files available in the torrent
    pub total_files: u32,
    /// The available files
    pub files: Vec<fx_torrent::File>,
}

impl TorrentInfo {
    pub fn by_filename(&self, filename: &str) -> Option<fx_torrent::File> {
        trace!(
            "Searching for torrent file {} within {:?}",
            filename,
            self.files
        );
        self.by_filename_without_directory(filename)
            .or_else(|| {
                debug!("Torrent file couldn't be found for {} without torrent directory, searching with torrent directory {:?}", filename, self.directory_name);
                self.by_filename_with_directory(filename)
            })
            .cloned()
    }

    pub fn largest_file(&self) -> Option<fx_torrent::File> {
        let mut largest_file_index: Option<usize> = None;
        let mut largest_file_size = 0;
        let mut index: usize = 0;

        for file in self.files.iter() {
            if file.len() > largest_file_size {
                largest_file_index = Some(index);
                largest_file_size = file.len();
            }

            index += 1;
        }

        largest_file_index.and_then(|e| self.files.get(e)).cloned()
    }

    fn by_filename_without_directory(&self, filename: &str) -> Option<&fx_torrent::File> {
        debug!(
            "Searching for torrent file {} without torrent directory",
            filename
        );
        self.files.iter().find(|e| {
            let filepath = Self::simplified_filepath(e.torrent_path.to_str().unwrap_or(""));
            let expected_filepath = Self::simplified_filepath(filename);

            trace!(
                "Checking if filepath \"{}\" matches filename \"{}\" without torrent directory",
                filepath,
                expected_filepath
            );
            filepath.eq_ignore_ascii_case(expected_filepath.as_str())
        })
    }

    fn by_filename_with_directory(&self, filename: &str) -> Option<&fx_torrent::File> {
        debug!(
            "Searching for torrent file {} with torrent directory {:?}",
            filename, self.directory_name
        );
        let torrent_directory_name = self.directory_name.clone();
        let expected_filepath = PathBuf::from(torrent_directory_name.unwrap_or("".to_string()))
            .join(filename)
            .to_str()
            .map(Self::simplified_filepath)
            .expect("expected a valid filepath to have been created");

        self.files.iter().find(|e| {
            let filepath = Self::simplified_filepath(e.torrent_path.to_str().unwrap_or(""));

            trace!(
                "Checking if filepath \"{}\" matches filename \"{}\" with torrent directory",
                filepath,
                expected_filepath
            );
            filepath.eq_ignore_ascii_case(expected_filepath.as_str())
        })
    }

    fn simplified_filepath(file_path: &str) -> String {
        file_path
            .replace("/", "")
            .replace("\\", "")
            .trim()
            .to_string()
    }
}

#[cfg(any(test, feature = "testing"))]
mod mock {
    use super::*;
    use fx_callback::Subscription;
    use mockall::mock;
    use std::fmt::{Display, Formatter};

    mock! {
        #[derive(Debug, Clone)]
        pub Torrent {}

        #[async_trait]
        impl Torrent for Torrent {
            fn handle(&self) -> TorrentHandle;
            async fn files(&self) -> Vec<fx_torrent::File>;
            async fn file_by_name(&self, name: &str) -> Option<fx_torrent::File>;
            async fn largest_file(&self) -> Option<fx_torrent::File>;
            async fn stream(&self, file: &fx_torrent::File) -> fx_torrent::Result<FileStream>;
            async fn has_piece(&self, piece: usize) -> bool;
            async fn prioritize_pieces(&self, pieces: &[PieceIndex]);
            async fn piece_priorities(&self) -> BTreeMap<PieceIndex, PiecePriority>;
            async fn sequential_mode(&self);
            async fn state(&self) -> TorrentState;
            fn stats(&self) -> &Metrics;
        }

        impl Callback<TorrentEvent> for Torrent {
            fn subscribe(&self) -> Subscription<TorrentEvent>;
        }
    }

    impl Display for MockTorrent {
        fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
            write!(f, "MockTorrent")
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use fx_torrent::TorrentFileInfo;

    #[test]
    fn test_torrent_info_by_filename_match_without_torrent_directory() {
        init_logger!();
        let filename = "lorem.mp4";
        let expected_result = create_torrent_file("/lorem.mp4", 1500);
        let info = TorrentInfo {
            handle: Default::default(),
            info_hash: String::new(),
            uri: "".to_string(),
            name: "".to_string(),
            directory_name: Some("torrentDirectory".to_string()),
            total_files: 0,
            files: vec![
                expected_result.clone(),
                create_torrent_file("ipsum.mp4", 18000),
            ],
        };

        let result = info.by_filename(filename);

        assert_eq!(Some(expected_result), result);
    }

    #[test]
    fn test_torrent_info_by_filename_match_with_torrent_directory() {
        init_logger!();
        let filename = "ipsum.mp4";
        let expected_result = create_torrent_file("torrentDirectory/ipsum.mp4", 23000);
        let info = TorrentInfo {
            handle: Default::default(),
            info_hash: String::new(),
            uri: "".to_string(),
            name: "".to_string(),
            directory_name: Some("torrentDirectory".to_string()),
            total_files: 0,
            files: vec![
                create_torrent_file("torrentDirectory/lorem.mp4", 18000),
                expected_result.clone(),
            ],
        };

        let result = info.by_filename(filename);

        assert_eq!(Some(expected_result), result);
    }

    #[test]
    fn test_torrent_info_largest_file() {
        let largest_file = create_torrent_file("file2", 230);
        let info = TorrentInfo {
            handle: Default::default(),
            info_hash: String::new(),
            uri: "".to_string(),
            name: "".to_string(),
            directory_name: None,
            total_files: 0,
            files: vec![
                create_torrent_file("file1", 150),
                largest_file.clone(),
                create_torrent_file("file3", 220),
            ],
        };

        let result = info.largest_file();

        assert_eq!(Some(largest_file), result);
    }

    #[test]
    fn test_normalize_filename() {
        let filename = "Lorem-Esta=";
        let expected_result = "loremesta".to_string();
        assert_eq!(expected_result, normalize_filename(filename));

        let filename = "FOO ";
        let expected_result = "foo".to_string();
        assert_eq!(expected_result, normalize_filename(filename));
    }

    fn create_torrent_file(relative_path: &str, length: u64) -> fx_torrent::File {
        fx_torrent::File {
            index: 0,
            torrent_path: PathBuf::from(relative_path),
            torrent_offset: 0,
            info: TorrentFileInfo {
                length,
                path: None,
                path_utf8: None,
                md5sum: None,
                attr: None,
                symlink_path: None,
                sha1: None,
            },
            priority: Default::default(),
            pieces: 0..100,
        }
    }

    mod file_by_name {
        use super::*;
        use crate::assert_timeout;
        use crate::testing::test_resource_filepath;
        use fx_torrent::{FxSession, SessionConfig};
        use std::time::Duration;
        use tempfile::{tempdir, TempDir};

        #[tokio::test]
        async fn test_single_file_torrent() {
            init_logger!();
            let filename = "debian-11.6.0-amd64-netinst.iso";
            let (torrent, _session, _temp_dir) = create_fx_torrent("single-file.torrent").await;

            let result = Torrent::file_by_name(&torrent, filename)
                .await
                .expect("expected the torrent file to have been found");

            assert_eq!(filename, result.filename());
        }

        #[tokio::test]
        async fn test_multi_file_torrent() {
            init_logger!();
            let filename = "Lorem.Ipsum.mp4";
            let (torrent, _session, _temp_dir) = create_fx_torrent("multi-file.torrent").await;

            let result = Torrent::file_by_name(&torrent, filename)
                .await
                .expect("expected the torrent file to have been found");

            assert_eq!(filename, result.filename());
        }

        #[tokio::test]
        async fn test_unknown_file() {
            init_logger!();
            let (torrent, _session, _temp_dir) = create_fx_torrent("single-file.torrent").await;

            let result = Torrent::file_by_name(&torrent, "unknown.mp4").await;

            assert_eq!(None, result);
        }

        /// Create a real torrent from the given test resource, as the mock torrent
        /// doesn't cover the file lookup logic.
        /// The returned session and temp directory need to be kept alive during the test.
        async fn create_fx_torrent(resource: &str) -> (fx_torrent::Torrent, FxSession, TempDir) {
            let temp_dir = tempdir().unwrap();
            let session = FxSession::builder()
                .config(
                    SessionConfig::builder()
                        .client_name("test")
                        .path(temp_dir.path())
                        .build(),
                )
                .build()
                .expect("expected the session to have been created");
            let uri = test_resource_filepath(resource);
            let torrent = session
                .add_torrent_from_uri(uri.to_str().unwrap(), TorrentFlags::Metadata)
                .await
                .expect("expected the torrent to have been added");

            assert_timeout!(
                Duration::from_secs(2),
                !torrent.files().await.is_empty(),
                "expected the torrent files to have been created"
            );

            (torrent, session, temp_dir)
        }
    }
}
