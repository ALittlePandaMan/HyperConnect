//! Offline vector maps, with coordinates in fractional Web Mercator world space.
//! Only visible cells are read. This module has no network or account access.
use std::{
    collections::HashSet,
    f64::consts::PI,
    fs::File,
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};

pub const MAGIC: &[u8; 8] = b"HCOSM02\0";
pub const WORLD: f64 = (1_u64 << 30) as f64;
pub const HEADER: u64 = 16;
pub const ENTRY: u64 = 20;
const LIMIT: usize = 48 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Datum {
    Wgs84 = 1,
    Gcj02 = 2,
}
impl Datum {
    pub fn for_device(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "autonavi" | "amap" | "gcj02" | "gcj-02" => Some(Self::Gcj02),
            "gps" | "wgs84" | "wgs-84" => Some(Self::Wgs84),
            _ => None,
        }
    }
}

/// Approximate forward transform used by the mainland packer.
pub fn mainland(lat: f64, lon: f64) -> (f64, f64) {
    let x = lon - 105.;
    let y = lat - 35.;
    let wave = |v: f64, a: f64, b: f64| (a * (v * PI).sin() + b * (v * PI / 3.).sin()) * 2. / 3.;
    let long_wave =
        |v: f64, a: f64| (a * (v * PI / 12.).sin() + 2. * a * (v * PI / 30.).sin()) * 2. / 3.;
    let common = wave(6. * x, 20., 20.);
    let root = x.abs().sqrt();
    let north = -100.
        + 2. * x
        + 3. * y
        + 0.2 * y * y
        + 0.1 * x * y
        + 0.2 * root
        + common
        + wave(y, 20., 40.)
        + long_wave(y, 160.);
    let east = 300.
        + x
        + 2. * y
        + 0.1 * x * x
        + 0.1 * x * y
        + 0.1 * root
        + common
        + wave(x, 20., 40.)
        + long_wave(x, 150.);
    let phi = lat.to_radians();
    let e2 = 0.006693421622965943;
    let q = 1. - e2 * phi.sin().powi(2);
    let n = 6378245. / q.sqrt();
    (
        lat + (north * q / (n * (1. - e2))).to_degrees(),
        lon + (east / (n * phi.cos())).to_degrees(),
    )
}

/// Project GCJ-02 fixes in the same WGS84 space as the OSM tile grid.
/// Only the local viewport and marker positions use this approximation.
pub fn wgs84(datum: Datum, (lat, lon): (f64, f64)) -> (f64, f64) {
    if datum == Datum::Wgs84
        || !(0.8293..=55.8271).contains(&lat)
        || !(72.004..=137.8347).contains(&lon)
    {
        return (lat, lon);
    }
    let (mut a, mut b) = (lat, lon);
    for _ in 0..4 {
        let (x, y) = mainland(a, b);
        a += lat - x;
        b += lon - y;
    }
    (a, b)
}

pub fn project(lat: f64, lon: f64) -> (f64, f64) {
    let y = lat
        .clamp(-85.05112878, 85.05112878)
        .to_radians()
        .tan()
        .asinh();
    ((lon + 180.) / 360., (1. - y / std::f64::consts::PI) / 2.)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum Kind {
    District,
    Campus,
    Green,
    Water,
    Stream,
    Building,
    Path,
    Street,
    Road,
    Arterial,
    Rail,
    Place,
}
impl Kind {
    pub fn area(self) -> bool {
        matches!(
            self,
            Self::District | Self::Campus | Self::Green | Self::Water | Self::Building
        )
    }
    fn decode(b: u8) -> io::Result<Self> {
        use Kind::*;
        [
            District, Campus, Green, Water, Stream, Building, Path, Street, Road, Arterial, Rail,
            Place,
        ]
        .get(b as usize)
        .copied()
        .ok_or_else(invalid)
    }
}

pub fn cell(level: u8, x: u32, y: u32) -> u64 {
    ((level as u64) << 48) | ((x as u64) << 24) | y as u64
}
pub fn level(z: u8) -> u8 {
    match z {
        0..=12 => 9,
        13..=15 => 12,
        _ => 15,
    }
}
pub fn world_size(z: u8) -> f64 {
    256. * 2f64.powi(z as i32)
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub struct View {
    /// Fractional world coordinates at the top left.
    pub left: f64,
    pub top: f64,
    pub width: f32,
    pub height: f32,
    pub zoom: u8,
    pub datum: Datum,
}
impl View {
    pub fn padded(self, p: f32) -> Self {
        let offset = p as f64 / world_size(self.zoom);
        Self {
            left: self.left - offset,
            top: self.top - offset,
            width: self.width + p * 2.,
            height: self.height + p * 2.,
            ..self
        }
    }
    pub fn offset(self, other: Self) -> (f32, f32) {
        let scale = world_size(self.zoom);
        (
            ((self.left - other.left) * scale) as f32,
            ((self.top - other.top) * scale) as f32,
        )
    }
    pub fn contains(self, other: Self) -> bool {
        let (dx, dy) = other.offset(self);
        self.zoom == other.zoom
            && self.datum == other.datum
            && dx >= 0.
            && dy >= 0.
            && dx + other.width <= self.width
            && dy + other.height <= self.height
    }
}

pub struct Feature {
    pub kind: Kind,
    pub name: String,
    pub points: Vec<(f32, f32)>,
}
pub struct Scene {
    pub view: View,
    pub features: Vec<Feature>,
}

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}
fn take<const N: usize>(s: &mut &[u8]) -> io::Result<[u8; N]> {
    let Some((v, tail)) = s.split_first_chunk::<N>() else {
        return Err(invalid());
    };
    *s = tail;
    Ok(*v)
}
fn read32(s: &mut &[u8]) -> io::Result<u32> {
    Ok(u32::from_le_bytes(take(s)?))
}

pub fn load(path: &Path, view: View) -> io::Result<Scene> {
    let mut file = File::open(path)?;
    let size = file.metadata()?.len();
    read_scene(&mut file, size, view)
}

fn read_scene(file: &mut (impl Read + Seek), size: u64, view: View) -> io::Result<Scene> {
    if !(10..=20).contains(&view.zoom)
        || !(1.0..=10000.).contains(&view.width)
        || !(1.0..=10000.).contains(&view.height)
        || !view.left.is_finite()
        || !view.top.is_finite()
    {
        return Err(invalid());
    }
    let mut header = [0; 16];
    file.read_exact(&mut header)?;
    if &header[..8] != MAGIC {
        return Err(invalid());
    }
    if header[8] != view.datum as u8 {
        return Err(io::ErrorKind::Unsupported.into());
    }
    let n = read32(&mut &header[12..])? as usize;
    if n > 500_000 || HEADER + ENTRY * n as u64 > size {
        return Err(invalid());
    }
    let mut index = vec![0; ENTRY as usize * n];
    file.read_exact(&mut index)?;
    let l = level(view.zoom);
    let tiles = (1 << l) as f64;
    let world = world_size(view.zoom);
    let range = |start: f64, w: f32| {
        let start_cell = (start * tiles).floor().max(0.) as u32;
        let end = ((start + w as f64 / world) * tiles).ceil().clamp(0., tiles) as u32;
        start_cell..end
    };
    let mut records = HashSet::new();
    let mut scene = Scene {
        view,
        features: vec![],
    };
    let mut bytes = Vec::new();
    let mut budget = LIMIT;
    for x in range(view.left, view.width) {
        for y in range(view.top, view.height) {
            let key = cell(l, x, y);
            let mut low = 0;
            let mut high = n;
            let entry = |i: usize| &index[i * ENTRY as usize..][..ENTRY as usize];
            while low < high {
                let i = (low + high) / 2;
                if u64::from_le_bytes(take(&mut entry(i))?) < key {
                    low = i + 1
                } else {
                    high = i
                }
            }
            if low >= n {
                continue;
            }
            let mut e = entry(low);
            if u64::from_le_bytes(take(&mut e)?) != key {
                continue;
            }
            let offset = u64::from_le_bytes(take(&mut e)?);
            let len = read32(&mut e)? as usize;
            if offset < HEADER + index.len() as u64 || offset > size || len as u64 > size - offset {
                return Err(invalid());
            }
            budget = budget.checked_sub(len).ok_or_else(invalid)?;
            bytes.resize(len, 0);
            file.seek(SeekFrom::Start(offset))?;
            file.read_exact(&mut bytes)?;
            let mut refs = bytes.as_slice();
            while !refs.is_empty() {
                let start = read32(&mut refs)?;
                let len = read32(&mut refs)?;
                if len > 525000 || records.len() > 150_000 {
                    return Err(invalid());
                }
                records.insert((start, len));
            }
        }
    }
    let mut sorted = records.into_iter().collect::<Vec<_>>();
    sorted.sort_unstable();
    let mut file = io::BufReader::with_capacity(8192, file);
    let mut position = file.stream_position()?;
    for (start, len) in sorted {
        let offset = HEADER + index.len() as u64 + start as u64;
        if offset + len as u64 > size {
            return Err(invalid());
        }
        budget = budget.checked_sub(len as usize).ok_or_else(invalid)?;
        bytes.resize(len as usize, 0);
        let distance = offset as i64 - position as i64;
        file.seek_relative(distance)?;
        file.read_exact(&mut bytes)?;
        position = offset + len as u64;
        scene.decode(&bytes)?;
    }
    scene.features.sort_by_key(|f| f.kind);
    Ok(scene)
}

impl Scene {
    fn decode(&mut self, mut bytes: &[u8]) -> io::Result<()> {
        let view = self.view;
        let world = world_size(view.zoom);
        let scale = world / WORLD;
        let left = view.left * world;
        let top = view.top * world;
        while !bytes.is_empty() {
            let [k, z, label_len, _] = take(&mut bytes)?;
            let kind = Kind::decode(k)?;
            let count = read32(&mut bytes)? as usize;
            if count == 0 || count > 65536 {
                return Err(invalid());
            }
            let Some((rec, tail)) = bytes.split_at_checked(label_len as usize + 8 * count) else {
                return Err(invalid());
            };
            bytes = tail;
            if view.zoom < z {
                continue;
            }
            let (name, mut coords) = rec.split_at(label_len as usize);
            let mut points = Vec::with_capacity(count);
            let mut lo = (f32::MAX, f32::MAX);
            let mut hi = (f32::MIN, f32::MIN);
            while !coords.is_empty() {
                let x = (read32(&mut coords)? as f64 * scale - left) as f32;
                let y = (read32(&mut coords)? as f64 * scale - top) as f32;
                lo = (lo.0.min(x), lo.1.min(y));
                hi = (hi.0.max(x), hi.1.max(y));
                if coords.is_empty()
                    || points
                        .last()
                        .is_none_or(|&(a, b): &(f32, f32)| (x - a).abs() + (y - b).abs() > 0.85)
                {
                    points.push((x, y));
                }
            }
            if hi.0 < 0. || hi.1 < 0. || lo.0 > view.width || lo.1 > view.height {
                continue;
            }
            if kind != Kind::Place && hi.0 - lo.0 < 1. && hi.1 - lo.1 < 1. {
                continue;
            }
            let name = std::str::from_utf8(name).map_err(|_| invalid())?;
            if name.chars().any(char::is_control) {
                return Err(invalid());
            }
            if self.features.len() >= 24000 {
                return Err(invalid());
            }
            self.features.push(Feature {
                kind,
                name: name.into(),
                points,
            });
        }
        Ok(())
    }
}

pub fn write_header(w: &mut impl Write, datum: Datum, n: u32) -> io::Result<()> {
    w.write_all(MAGIC)?;
    w.write_all(&[datum as u8, 0, 0, 0])?;
    w.write_all(&n.to_le_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn osm_alignment_preserves_gps_and_converts_mainland_fixes() {
        let point = (39.915, 116.404);
        assert_eq!(wgs84(Datum::Wgs84, point), point);
        let (lat, lon) = wgs84(Datum::Gcj02, (39.916404, 116.410244));
        assert!((lat - point.0).abs() < 0.00001 && (lon - point.1).abs() < 0.00001);
        assert_eq!(wgs84(Datum::Gcj02, (0., 0.)), (0., 0.));
    }
    fn view() -> View {
        View {
            left: 0.5,
            top: 0.5,
            width: 800.,
            height: 400.,
            zoom: 16,
            datum: Datum::Gcj02,
        }
    }
    fn sample() -> Vec<u8> {
        let mut out = vec![];
        write_header(&mut out, Datum::Gcj02, 2).unwrap();
        let text = "公园路".as_bytes();
        let mut data = vec![Kind::Road as u8, 14, text.len() as u8, 0];
        data.extend(2u32.to_le_bytes());
        data.extend(text);
        for value in [0, 64, 14000, 392] {
            data.extend(((1u32 << 29) + value).to_le_bytes());
        }
        for k in 0..2 {
            out.extend(cell(15, 16384 + k, 16384).to_le_bytes());
            out.extend((HEADER + 2 * ENTRY + data.len() as u64 + 8 * k as u64).to_le_bytes());
            out.extend(8u32.to_le_bytes());
        }
        out.extend_from_slice(&data);
        for _ in 0..2 {
            out.extend(0u32.to_le_bytes());
            out.extend((data.len() as u32).to_le_bytes());
        }
        out
    }
    fn read(data: &[u8], v: View) -> io::Result<Scene> {
        read_scene(&mut io::Cursor::new(data), data.len() as u64, v)
    }
    #[test]
    fn shared_geometry_is_read_once_and_moves_with_the_view() {
        let v = view().padded(154.);
        let data = sample();
        let scene = read(&data, v).unwrap();
        assert_eq!(scene.features.len(), 1);
        assert_eq!(scene.features[0].name, "公园路");
        assert_eq!(scene.features[0].points[0], (154., 155.));
        assert!(v.contains(view()));
        assert_eq!(v.offset(view()), (-154., -154.));
        assert!(!v.contains(View { zoom: 17, ..view() }));
        assert!(
            read(&data, View { left: 0.3, ..v })
                .unwrap()
                .features
                .is_empty()
        );
    }
    #[test]
    fn unknown_or_incompatible_coordinates_do_not_receive_a_map() {
        assert_eq!(Datum::for_device("autonavi"), Some(Datum::Gcj02));
        assert_eq!(Datum::for_device("baidu"), None);
        assert_eq!(Datum::for_device(""), None);
        assert!(
            matches!(read(&sample(),View{datum:Datum::Wgs84,..view()}),Err(e) if e.kind()==io::ErrorKind::Unsupported)
        );
    }
    #[test]
    fn corrupt_index_and_truncated_files_are_rejected() {
        let mut bytes = sample();
        for length in [0, 1, 15, 16, 36, bytes.len() - 1] {
            assert!(read(&bytes[..length], view()).is_err());
        }
        bytes[24..32].fill(255);
        assert!(read(&bytes, view()).is_err());
        bytes[..8].fill(0);
        assert!(read(&bytes, view()).is_err());
    }
}
