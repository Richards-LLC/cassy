//! Recording reader for CAS Factory terminal playback.
//!
//! The [`RecordingReader`] provides event iteration
//! for recorded terminal sessions.

use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;

use tracing::debug;

use crate::format::{FormatError, KeyframeEntry, KeyframeIndex, RecordingEvent, RecordingHeader};

/// Reader for recorded terminal sessions.
///
/// Provides fast seeking via keyframe index and sequential event reading.
/// The recording is decompressed on open for efficient random access.
///
/// # Example
///
/// ```ignore
/// let reader = RecordingReader::open("recording.rec")?;
///
/// // Get recording metadata
/// println!("Duration: {}ms", reader.duration_ms());
/// println!("Events: {}", reader.total_events());
///
/// for event in reader.read_all_events() {
///     match event? {
///         RecordingEvent::Output { timestamp_ms, data } => {
///             // Process output...
///         }
///         _ => {}
///     }
/// }
/// ```
pub struct RecordingReader {
    /// Decompressed recording data
    data: Vec<u8>,
    /// Parsed recording header
    header: RecordingHeader,
    /// Keyframe index for fast seeking
    index: KeyframeIndex,
    /// Offset where events start (after header)
    events_start_offset: usize,
    /// Offset where keyframe index starts
    index_offset: usize,
}

/// Position within the recording for iteration.
#[derive(Debug, Clone, Copy)]
pub struct ReadPosition {
    /// Byte offset within decompressed data
    offset: usize,
    /// Current timestamp in milliseconds
    pub timestamp_ms: u64,
}

impl RecordingReader {
    /// Open a recording file for reading.
    ///
    /// Decompresses the file and parses the header and keyframe index.
    /// Returns an error if the file is corrupted or invalid.
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, FormatError> {
        let path = path.as_ref();
        debug!("Opening recording: {:?}", path);

        // Read and decompress file
        let file = File::open(path)?;
        let file_size = file.metadata()?.len();
        let reader = BufReader::new(file);
        let mut decoder = zstd::stream::Decoder::new(reader)?;

        // Decompress to memory
        let mut decompressed = Vec::new();
        decoder.read_to_end(&mut decompressed)?;

        debug!(
            "Decompressed {} bytes -> {} bytes",
            file_size,
            decompressed.len()
        );

        Self::from_decompressed(decompressed)
    }

    /// Create a reader from already decompressed data.
    ///
    /// Useful for testing or when data is already in memory.
    pub fn from_decompressed(data: Vec<u8>) -> Result<Self, FormatError> {
        if data.len() < 12 {
            // Minimum: 4 (header_len) + 0 (header) + 8 (index_offset)
            return Err(FormatError::UnexpectedEof);
        }

        // Read index offset from last 8 bytes
        let index_offset_pos = data.len() - 8;
        let index_offset = u64::from_le_bytes(
            data[index_offset_pos..index_offset_pos + 8]
                .try_into()
                .map_err(|_| FormatError::CorruptedIndex)?,
        ) as usize;

        // Validate index offset
        if index_offset >= index_offset_pos {
            return Err(FormatError::CorruptedIndex);
        }

        // Read header
        let header_len = u32::from_le_bytes(
            data[0..4]
                .try_into()
                .map_err(|_| FormatError::UnexpectedEof)?,
        ) as usize;

        if 4 + header_len > data.len() {
            return Err(FormatError::UnexpectedEof);
        }

        let header: RecordingHeader = bincode::deserialize(&data[4..4 + header_len])?;
        header.validate()?;

        // Read keyframe index
        let index_len_pos = index_offset;
        if index_len_pos + 4 > index_offset_pos {
            return Err(FormatError::CorruptedIndex);
        }

        let index_len = u32::from_le_bytes(
            data[index_len_pos..index_len_pos + 4]
                .try_into()
                .map_err(|_| FormatError::CorruptedIndex)?,
        ) as usize;

        let index_data_start = index_len_pos + 4;
        if index_data_start + index_len > index_offset_pos {
            return Err(FormatError::CorruptedIndex);
        }

        let index: KeyframeIndex =
            bincode::deserialize(&data[index_data_start..index_data_start + index_len])?;

        let events_start_offset = 4 + header_len;

        debug!(
            "Loaded recording: {} events, {} keyframes, {}ms duration",
            index.total_events,
            index.entries.len(),
            index.total_duration_ms
        );

        Ok(Self {
            data,
            header,
            index,
            events_start_offset,
            index_offset,
        })
    }

    pub(crate) fn into_resume_parts(self) -> (Vec<u8>, RecordingHeader, KeyframeIndex) {
        (self.data.as_slice()[..self.index_offset].to_vec(), self.header, self.index)
    }

    /// Get the recording header.
    pub fn header(&self) -> &RecordingHeader {
        &self.header
    }

    /// Get the keyframe index.
    pub fn keyframe_index(&self) -> &KeyframeIndex {
        &self.index
    }

    /// Get the total duration in milliseconds.
    pub fn duration_ms(&self) -> u64 {
        self.index.total_duration_ms
    }

    /// Get the total number of events.
    pub fn total_events(&self) -> u64 {
        self.index.total_events
    }

    /// Get the number of keyframes.
    pub fn keyframe_count(&self) -> usize {
        self.index.entries.len()
    }

    /// Seek to the beginning of the recording.
    pub fn seek_to_start(&self) -> ReadPosition {
        ReadPosition {
            offset: self.events_start_offset,
            timestamp_ms: 0,
        }
    }

    /// Read the snapshot data for a keyframe.
    ///
    /// Returns the raw snapshot bytes that can be deserialized into terminal state.
    pub fn read_snapshot(&self, keyframe: &KeyframeEntry) -> Result<Vec<u8>, FormatError> {
        let data = self.data.as_slice();
        let offset = keyframe.snapshot_offset as usize;

        if offset + 4 > data.len() {
            return Err(FormatError::UnexpectedEof);
        }

        let snapshot_len = u32::from_le_bytes(
            data[offset..offset + 4]
                .try_into()
                .map_err(|_| FormatError::UnexpectedEof)?,
        ) as usize;

        let data_start = offset + 4;
        if data_start + snapshot_len > data.len() {
            return Err(FormatError::UnexpectedEof);
        }

        Ok(data[data_start..data_start + snapshot_len].to_vec())
    }

    /// Create an iterator over events starting from the given position.
    ///
    /// Events are yielded in chronological order until the end of the recording
    /// or the keyframe index is reached.
    pub fn read_events_from(&self, position: ReadPosition) -> EventIterator<'_> {
        // Build skip regions from keyframe snapshots
        // Each snapshot is stored as: u32 length + snapshot bytes
        let skip_regions: Vec<(usize, usize)> = self
            .index
            .entries
            .iter()
            .map(|kf| {
                let start = kf.snapshot_offset as usize;
                // Read snapshot length to calculate end
                let len = if start + 4 <= self.data.as_slice().len() {
                    u32::from_le_bytes(
                        self.data.as_slice()[start..start + 4]
                            .try_into()
                            .unwrap_or([0; 4]),
                    ) as usize
                } else {
                    0
                };
                (start, start + 4 + len) // (start, end) of snapshot region
            })
            .collect();

        EventIterator {
            data: self.data.as_slice(),
            offset: position.offset,
            end_offset: self.index_offset,
            skip_regions,
        }
    }

    /// Read all events in the recording.
    pub fn read_all_events(&self) -> EventIterator<'_> {
        self.read_events_from(self.seek_to_start())
    }
}

/// Iterator over recording events.
pub struct EventIterator<'a> {
    data: &'a [u8],
    offset: usize,
    end_offset: usize,
    /// Regions to skip (snapshot data): Vec of (start, end) byte offsets
    skip_regions: Vec<(usize, usize)>,
}

impl<'a> EventIterator<'a> {
    /// Check if current offset is in a skip region and return the end of that region
    fn in_skip_region(&self) -> Option<usize> {
        for &(start, end) in &self.skip_regions {
            if self.offset >= start && self.offset < end {
                return Some(end);
            }
        }
        None
    }
}

impl<'a> Iterator for EventIterator<'a> {
    type Item = Result<RecordingEvent, FormatError>;

    fn next(&mut self) -> Option<Self::Item> {
        // Skip over snapshot regions
        while let Some(skip_end) = self.in_skip_region() {
            self.offset = skip_end;
        }

        // Check if we've reached the index
        if self.offset >= self.end_offset {
            return None;
        }

        // Check for enough bytes for length prefix
        if self.offset + 4 > self.data.len() {
            return Some(Err(FormatError::UnexpectedEof));
        }

        // Read event length
        let event_len = match self.data[self.offset..self.offset + 4].try_into() {
            Ok(bytes) => u32::from_le_bytes(bytes) as usize,
            Err(_) => return Some(Err(FormatError::UnexpectedEof)),
        };

        let event_start = self.offset + 4;
        let event_end = event_start + event_len;

        // Check bounds
        if event_end > self.data.len() || event_end > self.end_offset + 4 {
            return Some(Err(FormatError::UnexpectedEof));
        }

        // Deserialize event
        let event: RecordingEvent = match bincode::deserialize(&self.data[event_start..event_end]) {
            Ok(e) => e,
            Err(e) => return Some(Err(FormatError::Bincode(e))),
        };

        // Advance offset
        self.offset = event_end;

        Some(Ok(event))
    }
}

#[cfg(test)]
mod tests {
    use crate::reader::*;
    use crate::writer::{RecordingWriter, WriterConfig};
    use tempfile::TempDir;

    async fn create_test_recording(dir: &TempDir) -> std::path::PathBuf {
        let config = WriterConfig {
            recordings_dir: dir.path().to_path_buf(),
            compression_level: 1,
            buffer_size: 16,
        };

        let mut writer =
            RecordingWriter::new(80, 24, "test-agent", "test-session", "worker", config)
                .await
                .unwrap();

        // Write some events
        writer.write_output(b"Hello, ").await.unwrap();
        writer.write_output(b"World!\n").await.unwrap();
        writer.write_resize(120, 40).await.unwrap();
        writer
            .write_keyframe(b"snapshot-data-here".to_vec())
            .await
            .unwrap();
        writer.write_output(b"After keyframe").await.unwrap();

        let file_path = writer.file_path().clone();
        writer.close().await.unwrap();

        file_path
    }

    #[tokio::test]
    async fn test_reader_opens_file() {
        let dir = TempDir::new().unwrap();
        let path = create_test_recording(&dir).await;

        let reader = RecordingReader::open(&path).unwrap();

        assert_eq!(reader.header().cols, 80);
        assert_eq!(reader.header().rows, 24);
        assert_eq!(reader.header().agent_name, "test-agent");
        // 5 events: 2 outputs + resize + keyframe + 1 output after keyframe
        assert_eq!(reader.total_events(), 5);
        assert_eq!(reader.keyframe_count(), 1);
    }

    #[tokio::test]
    async fn test_reader_iterates_events() {
        let dir = TempDir::new().unwrap();
        let path = create_test_recording(&dir).await;

        let reader = RecordingReader::open(&path).unwrap();
        let events: Vec<_> = reader.read_all_events().collect();

        // 5 events: Output, Output, Resize, Keyframe, Output
        assert_eq!(events.len(), 5);

        // Check first event
        match &events[0] {
            Ok(RecordingEvent::Output { data, .. }) => {
                assert_eq!(data, b"Hello, ");
            }
            _ => panic!("Expected Output event"),
        }

        // Check resize event (index 2)
        match &events[2] {
            Ok(RecordingEvent::Resize { cols, rows, .. }) => {
                assert_eq!(*cols, 120);
                assert_eq!(*rows, 40);
            }
            _ => panic!("Expected Resize event"),
        }

        // Check keyframe event (index 3)
        match &events[3] {
            Ok(RecordingEvent::Keyframe { .. }) => {}
            _ => panic!("Expected Keyframe event"),
        }

        // Check last output event (index 4)
        match &events[4] {
            Ok(RecordingEvent::Output { data, .. }) => {
                assert_eq!(data, b"After keyframe");
            }
            _ => panic!("Expected Output event after keyframe"),
        }
    }

    #[tokio::test]
    async fn test_reader_read_snapshot() {
        let dir = TempDir::new().unwrap();
        let path = create_test_recording(&dir).await;

        let reader = RecordingReader::open(&path).unwrap();

        if let Some(keyframe) = reader.keyframe_index().entries.first() {
            let snapshot = reader.read_snapshot(keyframe).unwrap();
            assert_eq!(snapshot, b"snapshot-data-here");
        }
    }

    #[tokio::test]
    async fn test_reader_handles_empty_recording() {
        let dir = TempDir::new().unwrap();
        let config = WriterConfig {
            recordings_dir: dir.path().to_path_buf(),
            compression_level: 1,
            buffer_size: 16,
        };

        let writer = RecordingWriter::new(80, 24, "empty-agent", "empty-session", "worker", config)
            .await
            .unwrap();

        let file_path = writer.file_path().clone();
        let stats = writer.close().await.unwrap();
        assert!(file_path.exists());
        assert_eq!(stats.total_events, 0);
        assert_eq!(stats.keyframe_count, 0);

        let reader = RecordingReader::open(&file_path).unwrap();

        assert_eq!(reader.total_events(), 0);
        assert_eq!(reader.keyframe_count(), 0);
        assert_eq!(reader.duration_ms(), 0);

        let events: Vec<_> = reader.read_all_events().collect();
        assert!(events.is_empty());
    }

    #[test]
    fn test_reader_handles_truncated_file() {
        // Create truncated data (too short)
        let result = RecordingReader::from_decompressed(vec![0, 1, 2, 3]);
        assert!(result.is_err());
    }

    #[test]
    fn test_reader_handles_invalid_index_offset() {
        // Create data with invalid index offset (pointing past end)
        let mut data = vec![0u8; 100];
        // Set index_offset to something huge
        let invalid_offset: u64 = 999999;
        data[92..100].copy_from_slice(&invalid_offset.to_le_bytes());

        let result = RecordingReader::from_decompressed(data);
        assert!(matches!(result, Err(FormatError::CorruptedIndex)));
    }
}
