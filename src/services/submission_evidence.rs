//! Private, bounded submission layers; never include these snapshots in public responses.
//!
//! The caller owns synchronization. Take owned dirty snapshots under its mutex, release
//! the guard, encode/store the PNG and metadata privately, then acknowledge each token
//! only after both saves succeed. Serialize saves or use versioned storage keys so an
//! older write cannot overwrite a newer saved image. Tokens belong to this store instance.

use std::{collections::VecDeque, net::IpAddr};

use super::canvas::{PlacementError, SIZE};

const MAX_LAYERS: usize = 8;

/// Holds at most 32,000,000 pixel bytes, excluding one owned snapshot and metadata.
#[derive(Default)]
pub(crate) struct SubmissionEvidence {
    layers: VecDeque<Layer>,
    sequence: u64,
}

struct Layer {
    snapshot: LayerSnapshot,
    dirty: bool,
}

/// Identifies one exact version, including across eviction and recreation of an IP.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SaveToken {
    ip: IpAddr,
    version: u64,
}

/// Owned private evidence, independent of the live layer and any caller-held mutex.
pub(crate) struct LayerSnapshot {
    pub(crate) ip: IpAddr,
    pub(crate) last_name: String,
    /// Caller-supplied UTC Unix seconds of the most recently recorded batch.
    pub(crate) last_at: i64,
    /// Store-wide monotonic version; not persistent across process restarts.
    pub(crate) version: u64,
    rgba: Vec<u8>,
}

impl SubmissionEvidence {
    /// Records an accepted batch, retaining each IP's most recent color per pixel.
    ///
    /// `data` is the Canvas::place payload (no message-type prefix): repeated three-byte
    /// little-endian indices followed by RGB bytes. Validation is atomic and follows
    /// Canvas's bounds. Call only after placement succeeds, with the accepted visitor
    /// name (at most 24 characters). IPs are canonicalized before grouping.
    ///
    /// Recency follows record order, not caller timestamps. The least recently active
    /// layer is evicted even if dirty. Identical submissions still update metadata,
    /// recency and version. Returns Invalid without mutation for malformed bytes or
    /// exhausted version numbers (after u64::MAX accepted batches).
    pub(crate) fn record(&mut self, ip: IpAddr, name: &str, at: i64, data: &[u8]) -> Result<(), PlacementError> {
        if data.is_empty() || data.len() > 6144 || !data.len().is_multiple_of(6) {
            return Err(PlacementError::Invalid);
        }
        for pixel in data.as_chunks::<6>().0 {
            let index = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]) as usize;
            if index >= SIZE * SIZE {
                return Err(PlacementError::Invalid);
            }
        }
        let version = self.sequence.checked_add(1).ok_or(PlacementError::Invalid)?;
        let ip = ip.to_canonical();
        let position = self.layers.iter().position(|layer| layer.snapshot.ip == ip);
        let mut layer = match position.and_then(|position| self.layers.remove(position)) {
            Some(layer) => layer,
            None => {
                // Free an evicted buffer before allocating its replacement.
                if self.layers.len() == MAX_LAYERS {
                    self.layers.pop_front();
                }
                Layer {
                    snapshot: LayerSnapshot {
                        ip,
                        last_name: String::new(),
                        last_at: at,
                        version,
                        rgba: vec![0; SIZE * SIZE * 4],
                    },
                    dirty: true,
                }
            }
        };
        for pixel in data.as_chunks::<6>().0 {
            let index = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], 0]) as usize;
            let offset = index * 4;
            layer.snapshot.rgba[offset..offset + 4].copy_from_slice(&[pixel[3], pixel[4], pixel[5], 255]);
        }
        layer.snapshot.last_name = name.chars().take(24).collect();
        layer.snapshot.last_at = at;
        layer.snapshot.version = version;
        layer.dirty = true;
        self.sequence = version;
        self.layers.push_back(layer);
        Ok(())
    }

    pub(crate) fn dirty_ips(&self) -> Vec<IpAddr> {
        self.layers
            .iter()
            .filter(|layer| layer.dirty)
            .map(|layer| layer.snapshot.ip)
            .collect()
    }

    /// Copy only one layer so saving never duplicates the whole evidence store.
    pub(crate) fn snapshot(&self, ip: IpAddr) -> Option<LayerSnapshot> {
        self.layers
            .iter()
            .find(|layer| layer.dirty && layer.snapshot.ip == ip)
            .map(|layer| LayerSnapshot {
                ip: layer.snapshot.ip,
                last_name: layer.snapshot.last_name.clone(),
                last_at: layer.snapshot.last_at,
                version: layer.snapshot.version,
                rgba: layer.snapshot.rgba.clone(),
            })
    }

    #[cfg(test)]
    pub(crate) fn dirty_snapshots(&self) -> Vec<LayerSnapshot> {
        self.layers
            .iter()
            .filter(|layer| layer.dirty)
            .map(|layer| LayerSnapshot {
                ip: layer.snapshot.ip,
                last_name: layer.snapshot.last_name.clone(),
                last_at: layer.snapshot.last_at,
                version: layer.snapshot.version,
                rgba: layer.snapshot.rgba.clone(),
            })
            .collect()
    }

    /// Marks only this successfully stored version clean. Stale/evicted tokens are no-ops.
    /// Returns true only when a dirty layer was actually acknowledged.
    pub(crate) fn mark_saved(&mut self, token: SaveToken) -> bool {
        let Some(layer) = self
            .layers
            .iter_mut()
            .find(|layer| layer.snapshot.ip == token.ip && layer.snapshot.version == token.version)
        else {
            return false;
        };
        std::mem::replace(&mut layer.dirty, false)
    }
}

impl LayerSnapshot {
    pub(crate) fn token(&self) -> SaveToken {
        SaveToken {
            ip: self.ip,
            version: self.version,
        }
    }

    /// Encodes RGBA8 without compositing: untouched pixels remain transparent black,
    /// while every submitted color, including white, is fully opaque.
    /// IP/name/time/version must be saved separately in private metadata.
    pub(crate) fn encode_png(&self) -> Result<Vec<u8>, png::EncodingError> {
        let mut bytes = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut bytes, SIZE as u32, SIZE as u32);
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            let mut writer = encoder.write_header()?;
            writer.write_image_data(&self.rgba)?;
            writer.finish()?;
        }
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn ip(last: u8) -> IpAddr {
        IpAddr::from([192, 0, 2, last])
    }

    fn pixel(index: usize, rgb: [u8; 3]) -> [u8; 6] {
        let index = (index as u32).to_le_bytes();
        [index[0], index[1], index[2], rgb[0], rgb[1], rgb[2]]
    }

    #[test]
    fn retains_asymmetric_indices_and_exact_colors_across_batches() {
        let mut evidence = SubmissionEvidence::default();
        let index = 713 * SIZE + 257;
        let data = [pixel(index, [19, 83, 247]), pixel(SIZE * SIZE - 1, [1, 2, 3])].concat();
        evidence.record(ip(1), "first", 100, &data).unwrap();
        evidence.record(ip(1), "latest", 101, &pixel(0, [211, 5, 99])).unwrap();
        let snapshot = evidence.dirty_snapshots().pop().unwrap();
        assert_eq!(&snapshot.rgba[index * 4..index * 4 + 4], &[19, 83, 247, 255]);
        assert_eq!(&snapshot.rgba[(SIZE * SIZE - 1) * 4..], &[1, 2, 3, 255]);
        assert_eq!(&snapshot.rgba[..4], &[211, 5, 99, 255]);
        assert_eq!(
            (
                snapshot.ip,
                snapshot.last_name.as_str(),
                snapshot.last_at,
                snapshot.version
            ),
            (ip(1), "latest", 101, 2)
        );
    }

    #[test]
    fn isolates_ip_layers_and_last_submission_wins_within_each_layer() {
        let mut evidence = SubmissionEvidence::default();
        evidence.record(ip(1), "one", 1, &pixel(123, [1, 2, 3])).unwrap();
        evidence.record(ip(2), "two", 2, &pixel(123, [4, 5, 6])).unwrap();
        let data = [pixel(123, [7, 8, 9]), pixel(123, [10, 11, 12])].concat();
        evidence.record(ip(1), "one", 3, &data).unwrap();
        let snapshots = evidence.dirty_snapshots();
        assert_eq!(
            &snapshots.iter().find(|s| s.ip == ip(1)).unwrap().rgba[492..496],
            &[10, 11, 12, 255]
        );
        assert_eq!(
            &snapshots.iter().find(|s| s.ip == ip(2)).unwrap().rgba[492..496],
            &[4, 5, 6, 255]
        );
    }

    #[test]
    fn png_round_trip_preserves_white_and_untouched_alpha() {
        let mut evidence = SubmissionEvidence::default();
        evidence.record(ip(1), "white", 1, &pixel(SIZE + 3, [255; 3])).unwrap();
        let snapshot = evidence.dirty_snapshots().pop().unwrap();
        let mut reader = png::Decoder::new(Cursor::new(snapshot.encode_png().unwrap()))
            .read_info()
            .unwrap();
        let mut decoded = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut decoded).unwrap();
        assert_eq!(
            (info.width, info.height, info.color_type, info.bit_depth),
            (1000, 1000, png::ColorType::Rgba, png::BitDepth::Eight)
        );
        assert_eq!(&decoded[(SIZE + 3) * 4..(SIZE + 4) * 4], &[255; 4]);
        assert_eq!(&decoded[..4], &[0; 4]);
        assert_eq!(decoded, snapshot.rgba);
    }

    #[test]
    fn evicts_least_recently_active_ip_even_with_equal_or_older_timestamps() {
        let mut evidence = SubmissionEvidence::default();
        for last in 1..=MAX_LAYERS as u8 {
            evidence.record(ip(last), "name", 10, &pixel(0, [last; 3])).unwrap();
        }
        evidence.record(ip(1), "active", 1, &pixel(1, [1; 3])).unwrap();
        evidence
            .record(ip(MAX_LAYERS as u8 + 1), "new", 0, &pixel(0, [17; 3]))
            .unwrap();
        assert_eq!(evidence.layers.len(), MAX_LAYERS);
        assert!(evidence.layers.iter().any(|layer| layer.snapshot.ip == ip(1)));
        assert!(!evidence.layers.iter().any(|layer| layer.snapshot.ip == ip(2)));
        assert_eq!(
            evidence
                .layers
                .iter()
                .map(|layer| layer.snapshot.rgba.len())
                .sum::<usize>(),
            32_000_000
        );
    }

    #[test]
    fn older_acknowledgment_cannot_clean_a_submission_arriving_during_save() {
        let mut evidence = SubmissionEvidence::default();
        evidence.record(ip(1), "old", 1, &pixel(0, [1; 3])).unwrap();
        let saving = evidence.dirty_snapshots().pop().unwrap();
        evidence.record(ip(1), "new", 2, &pixel(0, [2; 3])).unwrap();
        assert!(!evidence.mark_saved(saving.token()));
        assert_eq!(&saving.rgba[..4], &[1, 1, 1, 255]);
        let pending = evidence.dirty_snapshots().pop().unwrap();
        assert_eq!(pending.last_name, "new");
        assert!(evidence.mark_saved(pending.token()));
        assert!(evidence.dirty_snapshots().is_empty());
        assert!(!evidence.mark_saved(pending.token()));
    }

    #[test]
    fn evicted_tokens_cannot_clean_recreated_ip_layers() {
        let mut evidence = SubmissionEvidence::default();
        evidence.record(ip(1), "old", 1, &pixel(0, [1; 3])).unwrap();
        let saving = evidence.dirty_snapshots().pop().unwrap();
        for last in 2..=MAX_LAYERS as u8 + 1 {
            evidence.record(ip(last), "other", 1, &pixel(0, [2; 3])).unwrap();
        }
        evidence.record(ip(1), "back", 1, &pixel(1, [3; 3])).unwrap();
        assert!(!evidence.mark_saved(saving.token()));
        let layer = evidence.layers.back().unwrap();
        assert!(layer.dirty);
        assert_eq!(&layer.snapshot.rgba[..4], &[0; 4]);
    }

    #[test]
    fn rejects_entire_invalid_batch_without_mutation() {
        let mut evidence = SubmissionEvidence::default();
        evidence.record(ip(1), "valid", 1, &pixel(0, [1; 3])).unwrap();
        for data in [
            vec![],
            vec![0; 5],
            vec![0; 6150],
            [pixel(0, [9; 3]), pixel(SIZE * SIZE, [9; 3])].concat(),
        ] {
            assert!(evidence.record(ip(2), "invalid", 2, &data).is_err());
        }
        assert_eq!(evidence.sequence, 1);
        assert_eq!(evidence.layers.len(), 1);
        assert_eq!(&evidence.layers[0].snapshot.rgba[..4], &[1, 1, 1, 255]);
    }

    #[test]
    fn canonicalizes_ipv4_mapped_addresses_and_dirties_identical_submissions() {
        let mut evidence = SubmissionEvidence::default();
        let data = pixel(0, [1; 3]);
        evidence.record(ip(1), "first", 1, &data).unwrap();
        let token = evidence.dirty_snapshots().pop().unwrap().token();
        assert!(evidence.mark_saved(token));
        let mapped = "::ffff:192.0.2.1".parse().unwrap();
        evidence.record(mapped, "second", 2, &data).unwrap();
        assert_eq!(evidence.layers.len(), 1);
        assert!(evidence.layers[0].dirty);
        assert_eq!(evidence.layers[0].snapshot.version, 2);
    }
}
