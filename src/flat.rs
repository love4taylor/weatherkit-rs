// A bounded reader and writer for the pinned WeatherKit table descriptors.
// Overlay offsets refer to the original arena, copied with its alignment intact.
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, sync::LazyLock};

// serde_json cannot hold a non-finite number. Keep this marker only
// in pending numeric fields so unmatched forecast rows are harmless.
pub(crate) const NAN_FIELD: &str = "NaN";

const MAX_DEPTH: u8 = 48;
const MAX_ITEMS: usize = 8192;
const MAX_NODES: usize = 65_536;
type WireResult<T> = Result<T, ()>;

#[derive(Deserialize)]
struct Schema {
    tables: BTreeMap<String, Vec<Option<Field>>>,
    enums: BTreeMap<String, Enum>,
}

#[derive(Deserialize)]
struct Field {
    name: String,
    #[serde(rename = "type")]
    ty: String,
    #[serde(default)]
    vector: bool,
    #[serde(default)]
    optional: bool,
    #[serde(default)]
    default: Option<Value>,
}

#[derive(Deserialize)]
struct Enum {
    #[serde(rename = "type")]
    ty: String,
    values: BTreeMap<String, i64>,
}

static WK2: LazyLock<Schema> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../vendor/weatherkit/wk2-schema.json")).unwrap()
});
static WK3: LazyLock<Schema> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../vendor/weatherkit/wk3-schema.json")).unwrap()
});

pub(crate) fn supports_condition(wk3: bool, condition: &str) -> bool {
    let schema = if wk3 { &*WK3 } else { &*WK2 };
    schema.enums["ConditionType"].values.contains_key(condition)
}

impl Schema {
    fn root(&self) -> &[Option<Field>] {
        &self.tables["Weather"]
    }

    fn lookup(&self, key: &str) -> Option<(usize, &Field)> {
        self.root().iter().enumerate().find_map(|(index, field)| {
            field
                .as_ref()
                .filter(|field| field.name == key)
                .map(|field| (index, field))
        })
    }

    fn kind(&self, ty: &str) -> WireResult<Kind> {
        if self.tables.contains_key(ty) {
            return Ok(Kind::Offset);
        }
        let storage = self.enums.get(ty).map_or(ty, |item| item.ty.as_str());
        match storage {
            "string" => Ok(Kind::Offset),
            "bool" | "byte" | "ubyte" => Ok(Kind::Byte),
            "short" | "ushort" => Ok(Kind::Short),
            "uint" | "int" | "float" => Ok(Kind::Word),
            "ulong" | "long" | "double" => Ok(Kind::Wide),
            _ => Err(()),
        }
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Byte,
    Short,
    Word,
    Wide,
    Offset,
}

impl Kind {
    fn width(self) -> usize {
        match self {
            Self::Byte => 1,
            Self::Short => 2,
            Self::Word | Self::Offset => 4,
            Self::Wide => 8,
        }
    }
}

#[derive(Clone, Copy)]
struct Table<'a> {
    data: &'a [u8],
    position: usize,
    object_size: usize,
    slots: &'a [u8],
}

fn raw<const N: usize>(bytes: &[u8], at: usize) -> WireResult<[u8; N]> {
    bytes
        .get(at..at.checked_add(N).ok_or(())?)
        .ok_or(())?
        .try_into()
        .map_err(|_| ())
}

fn offset(bytes: &[u8], field: usize) -> WireResult<usize> {
    let displacement = u32::from_le_bytes(raw(bytes, field)?) as usize;
    let position = field.checked_add(displacement).ok_or(())?;
    if displacement < 4 || position >= bytes.len() {
        return Err(());
    }
    Ok(position)
}

impl<'a> Table<'a> {
    fn read(data: &'a [u8], position: usize) -> WireResult<Self> {
        let displacement = i32::from_le_bytes(raw(data, position)?) as i64;
        let begin = usize::try_from(position as i64 - displacement).map_err(|_| ())?;
        let size = u16::from_le_bytes(raw(data, begin)?) as usize;
        let object_size = u16::from_le_bytes(raw(data, begin + 2)?) as usize;
        if size < 4
            || !size.is_multiple_of(2)
            || object_size < 4
            || position.checked_add(object_size).ok_or(())? > data.len()
            || displacement == 0
        {
            return Err(());
        }
        let slots = data
            .get(begin + 4..begin.checked_add(size).ok_or(())?)
            .ok_or(())?;
        Ok(Self {
            data,
            position,
            object_size,
            slots,
        })
    }

    fn count(self) -> usize {
        self.slots.len() / 2
    }

    fn field(self, slot: usize, width: usize) -> WireResult<Option<usize>> {
        if slot >= self.count() {
            return Ok(None);
        }
        let relative = u16::from_le_bytes(raw(self.slots, slot * 2)?) as usize;
        if relative == 0 {
            return Ok(None);
        }
        if relative < 4 || relative + width > self.object_size {
            return Err(());
        }
        let pos = self.position + relative;
        if !pos.is_multiple_of(width) {
            return Err(());
        }
        Ok(Some(pos))
    }
}

fn scalar(data: &[u8], position: usize, ty: &str) -> WireResult<Value> {
    let value = match ty {
        "bool" => match raw::<1>(data, position)?[0] {
            0 => Value::Bool(false),
            1 => Value::Bool(true),
            _ => return Err(()),
        },
        "byte" => json!(i8::from_le_bytes(raw(data, position)?)),
        "ubyte" => json!(u8::from_le_bytes(raw(data, position)?)),
        "short" => json!(i16::from_le_bytes(raw(data, position)?)),
        "ushort" => json!(u16::from_le_bytes(raw(data, position)?)),
        "int" => json!(i32::from_le_bytes(raw(data, position)?)),
        "uint" => json!(u32::from_le_bytes(raw(data, position)?)),
        "long" => json!(i64::from_le_bytes(raw(data, position)?)),
        "ulong" => json!(u64::from_le_bytes(raw(data, position)?)),
        "float" => json!(f32::from_le_bytes(raw(data, position)?)),
        "double" => json!(f64::from_le_bytes(raw(data, position)?)),
        _ => return Err(()),
    };
    if value.is_null() {
        return Err(());
    }
    Ok(value)
}

// An absent UUID field is valid. A present UUID table must contain exactly 16 bytes.
fn validate_uuid(ty: &str, fields: &Map<String, Value>) -> WireResult<()> {
    if ty == "UUID" && fields.get("bytes").and_then(Value::as_array).map(Vec::len) != Some(16) {
        return Err(());
    }
    Ok(())
}

struct Reader<'a> {
    schema: &'a Schema,
    bytes: &'a [u8],
    budget: usize,
}

impl Reader<'_> {
    fn charge(&mut self, amount: usize) -> WireResult<()> {
        self.budget = self.budget.checked_sub(amount).ok_or(())?;
        Ok(())
    }

    fn table(&mut self, name: &str, position: usize, depth: u8) -> WireResult<Value> {
        if depth > MAX_DEPTH {
            return Err(());
        }
        let table = Table::read(self.bytes, position)?;
        let fields = self.schema.tables.get(name).ok_or(())?;
        if table.count() > fields.len() {
            return Err(());
        }
        self.charge(fields.len())?;
        let mut values = Map::new();
        for (slot, field) in fields.iter().enumerate() {
            let Some(field) = field else {
                if table.field(slot, 1)?.is_some() {
                    return Err(());
                }
                continue;
            };
            let kind = self.schema.kind(&field.ty)?;
            let width = if field.vector { 4 } else { kind.width() };
            let position = table.field(slot, width)?;
            let value = match (position, field.vector, kind) {
                (Some(position), true, _) => {
                    let vector = offset(self.bytes, position)?;
                    let count = u32::from_le_bytes(raw(self.bytes, vector)?) as usize;
                    if count > MAX_ITEMS || vector + 4 + count * kind.width() > self.bytes.len() {
                        return Err(());
                    }
                    self.charge(count)?;
                    let mut entries = Vec::with_capacity(count);
                    for index in 0..count {
                        entries.push(self.item(
                            &field.ty,
                            vector + 4 + index * kind.width(),
                            depth,
                        )?);
                    }
                    Value::Array(entries)
                }
                (Some(position), false, _) => self.item(&field.ty, position, depth)?,
                (None, true, _) => continue,
                (None, _, Kind::Offset) => continue,
                (None, false, _) if field.optional => continue,
                (None, false, _) => {
                    let fallback = field.default.clone().unwrap_or(scalar(
                        &[0; 8],
                        0,
                        self.schema
                            .enums
                            .get(&field.ty)
                            .map_or(field.ty.as_str(), |item| item.ty.as_str()),
                    )?);
                    self.enum_name(&field.ty, fallback)?
                }
            };
            values.insert(field.name.clone(), value);
        }
        validate_uuid(name, &values)?;
        Ok(Value::Object(values))
    }

    fn enum_name(&self, ty: &str, value: Value) -> WireResult<Value> {
        if let Some(enumeration) = self.schema.enums.get(ty) {
            let code = value.as_i64().ok_or(())?;
            let name = enumeration
                .values
                .iter()
                .find(|(_, candidate)| **candidate == code)
                .ok_or(())?
                .0;
            Ok(Value::String(name.clone()))
        } else {
            Ok(value)
        }
    }

    fn item(&mut self, ty: &str, position: usize, depth: u8) -> WireResult<Value> {
        if self.schema.tables.contains_key(ty) {
            return self.table(ty, offset(self.bytes, position)?, depth + 1);
        }
        if ty == "string" {
            let start = offset(self.bytes, position)?;
            let size = u32::from_le_bytes(raw(self.bytes, start)?) as usize;
            // Charge string bytes in units of 64 to bound replay of shared strings.
            self.charge(size.div_ceil(64))?;
            let end = start + 4 + size;
            if self.bytes.get(end) != Some(&0) {
                return Err(());
            }
            let text =
                std::str::from_utf8(self.bytes.get(start + 4..end).ok_or(())?).map_err(|_| ())?;
            return Ok(Value::String(text.into()));
        }
        let storage = self
            .schema
            .enums
            .get(ty)
            .map_or(ty, |item| item.ty.as_str());
        self.enum_name(ty, scalar(self.bytes, position, storage)?)
    }
}

struct Writer<'a> {
    schema: &'a Schema,
    bytes: Vec<u8>,
    limit: usize,
}

impl Writer<'_> {
    fn room(&mut self, size: usize) -> WireResult<usize> {
        let start = self.bytes.len();
        let end = start.checked_add(size).ok_or(())?;
        if end > self.limit {
            return Err(());
        }
        self.bytes.resize(end, 0);
        Ok(start)
    }

    fn align(&mut self, width: usize) -> WireResult<()> {
        self.room(self.bytes.len().next_multiple_of(width) - self.bytes.len())?;
        Ok(())
    }

    fn put(&mut self, at: usize, bytes: &[u8]) {
        self.bytes[at..at + bytes.len()].copy_from_slice(bytes);
    }

    fn link(&mut self, field: usize, target: usize) -> WireResult<()> {
        let distance: u32 = target
            .checked_sub(field)
            .ok_or(())?
            .try_into()
            .map_err(|_| ())?;
        if distance < 4 {
            return Err(());
        }
        self.put(field, &distance.to_le_bytes());
        Ok(())
    }

    fn layout(&mut self, widths: &[Option<usize>]) -> WireResult<(usize, Vec<Option<usize>>)> {
        let alignment = widths.iter().copied().flatten().max().unwrap_or(4).max(4);
        self.align(2)?;
        let vtable = self.room(4 + 2 * widths.len())?;
        self.align(alignment)?;
        let start = self.room(4)?;
        let mut locations = Vec::with_capacity(widths.len());
        for (slot, width) in widths.iter().enumerate() {
            let position = if let Some(width) = width {
                self.align(*width)?;
                let location = self.room(*width)?;
                let relative = u16::try_from(location - start).map_err(|_| ())?;
                self.put(vtable + 4 + slot * 2, &relative.to_le_bytes());
                Some(location)
            } else {
                None
            };
            locations.push(position);
        }
        let vtable_size = u16::try_from(4 + 2 * widths.len()).map_err(|_| ())?;
        let object_size = u16::try_from(self.bytes.len() - start).map_err(|_| ())?;
        let displacement = i32::try_from(start - vtable).map_err(|_| ())?;
        self.put(vtable, &vtable_size.to_le_bytes());
        self.put(vtable + 2, &object_size.to_le_bytes());
        self.put(start, &displacement.to_le_bytes());
        Ok((start, locations))
    }

    fn table(&mut self, ty: &str, value: &Value, depth: u8) -> WireResult<usize> {
        if depth > MAX_DEPTH {
            return Err(());
        }
        let object = value.as_object().ok_or(())?;
        validate_uuid(ty, object)?;
        let fields = self.schema.tables.get(ty).ok_or(())?;
        let fields: Vec<_> = fields
            .iter()
            .map(|field| {
                field.as_ref().and_then(|field| {
                    object
                        .get(&field.name)
                        .filter(|value| !value.is_null())
                        .map(|value| (field, value))
                })
            })
            .collect();
        let widths = fields
            .iter()
            .map(|item| {
                item.map(|(field, _)| {
                    if field.vector {
                        Ok(4)
                    } else {
                        self.schema.kind(&field.ty).map(Kind::width)
                    }
                })
                .transpose()
            })
            .collect::<WireResult<Vec<_>>>()?;
        let (start, slots) = self.layout(&widths)?;
        for (field, position) in fields.into_iter().zip(slots) {
            if let (Some((field, value)), Some(position)) = (field, position) {
                if field.vector {
                    let entries = value.as_array().ok_or(())?;
                    if entries.len() > MAX_ITEMS {
                        return Err(());
                    }
                    let size = self.schema.kind(&field.ty)?.width();
                    self.align(4)?;
                    if size == 8 && !(self.bytes.len() + 4).is_multiple_of(8) {
                        self.room(4)?;
                    }
                    let vector = self.room(4 + entries.len() * size)?;
                    self.put(vector, &(entries.len() as u32).to_le_bytes());
                    self.link(position, vector)?;
                    for (index, entry) in entries.iter().enumerate() {
                        self.item(&field.ty, vector + 4 + index * size, entry, depth)?;
                    }
                } else {
                    self.item(&field.ty, position, value, depth)?;
                }
            }
        }
        Ok(start)
    }

    fn item(&mut self, ty: &str, position: usize, value: &Value, depth: u8) -> WireResult<()> {
        if ty == "string" {
            let text = value.as_str().ok_or(())?;
            let length = u32::try_from(text.len()).map_err(|_| ())?;
            self.align(4)?;
            let string = self.room(5 + text.len())?;
            self.put(string, &length.to_le_bytes());
            self.put(string + 4, text.as_bytes());
            return self.link(position, string);
        }
        if self.schema.tables.contains_key(ty) {
            let start = self.table(ty, value, depth + 1)?;
            return self.link(position, start);
        }
        let enum_value;
        let (ty, value) = if let Some(enumeration) = self.schema.enums.get(ty) {
            enum_value = json!(
                *enumeration
                    .values
                    .get(value.as_str().ok_or(())?)
                    .ok_or(())?
            );
            (enumeration.ty.as_str(), &enum_value)
        } else {
            (ty, value)
        };
        macro_rules! signed {
            ($type:ty) => {
                <$type>::try_from(value.as_i64().ok_or(())?)
                    .map_err(|_| ())?
                    .to_le_bytes()
            };
        }
        macro_rules! unsigned {
            ($type:ty) => {
                <$type>::try_from(value.as_u64().ok_or(())?)
                    .map_err(|_| ())?
                    .to_le_bytes()
            };
        }
        match ty {
            "bool" => self.put(position, &[u8::from(value.as_bool().ok_or(())?)]),
            "byte" => self.put(position, &signed!(i8)),
            "ubyte" => self.put(position, &unsigned!(u8)),
            "short" => self.put(position, &signed!(i16)),
            "ushort" => self.put(position, &unsigned!(u16)),
            "int" => self.put(position, &signed!(i32)),
            "uint" => self.put(position, &unsigned!(u32)),
            "long" => self.put(position, &signed!(i64)),
            "ulong" => self.put(position, &unsigned!(u64)),
            "float" => {
                let number = value.as_f64().ok_or(())? as f32;
                if !number.is_finite() {
                    return Err(());
                }
                self.put(position, &number.to_le_bytes());
            }
            "double" => self.put(position, &value.as_f64().ok_or(())?.to_le_bytes()),
            _ => return Err(()),
        }
        Ok(())
    }
}

pub struct WeatherBuffer<'a> {
    root: Table<'a>,
    schema: &'static Schema,
}

impl<'a> WeatherBuffer<'a> {
    pub fn new(bytes: &'a [u8], version: u8) -> WireResult<Self> {
        let schema = if version != 3 { &*WK2 } else { &*WK3 };
        let root = Table::read(bytes, offset(bytes, 0)?)?;
        Ok(Self { root, schema })
    }

    pub fn get(&self, name: &str) -> WireResult<Option<Value>> {
        let (slot, field) = self.schema.lookup(name).ok_or(())?;
        let Some(position) = self.root.field(slot, 4)? else {
            return Ok(None);
        };
        let mut reader = Reader {
            schema: self.schema,
            bytes: self.root.data,
            budget: MAX_NODES,
        };
        reader
            .table(&field.ty, offset(self.root.data, position)?, 0)
            .map(Some)
    }

    pub fn overlay(&self, changes: &Map<String, Value>, limit: usize) -> Option<Vec<u8>> {
        self.try_overlay(changes, limit).ok().flatten()
    }

    fn try_overlay(
        &self,
        changes: &Map<String, Value>,
        limit: usize,
    ) -> WireResult<Option<Vec<u8>>> {
        if changes.is_empty() {
            return Ok(None);
        }
        let original = self.root.data;
        let mut writer = Writer {
            schema: self.schema,
            bytes: vec![0; 8],
            limit,
        };
        writer.put(4, original.get(4..8).ok_or(())?);
        let count = self.root.count().max(self.schema.root().len());
        let original_slots = (0..count)
            .map(|slot| {
                self.root
                    .field(slot, 4)?
                    .map(|position| offset(original, position))
                    .transpose()
            })
            .collect::<WireResult<Vec<_>>>()?;
        let widths: Vec<_> = (0..count)
            .map(|index| {
                let changed = self
                    .schema
                    .root()
                    .get(index)
                    .and_then(Option::as_ref)
                    .is_some_and(|field| changes.contains_key(&field.name));
                (changed || original_slots[index].is_some()).then_some(4)
            })
            .collect();
        let (root, fields) = writer.layout(&widths)?;
        writer.link(0, root)?;
        let mut keep = Vec::new();
        let mut changed = false;
        for (index, position) in fields.into_iter().enumerate() {
            let Some(position) = position else {
                continue;
            };
            let original_slot = original_slots[index];
            if let Some(field) = self.schema.root().get(index).and_then(Option::as_ref)
                && let Some(value) = changes.get(&field.name)
            {
                let saved = writer.bytes.len();
                match writer.table(&field.ty, value, 0) {
                    Ok(target) => {
                        writer.link(position, target)?;
                        changed = true;
                        continue;
                    }
                    Err(()) => writer.bytes.truncate(saved),
                }
            }
            if let Some(target) = original_slot {
                keep.push((position, target));
            } else {
                let displacement = i32::from_le_bytes(raw(&writer.bytes, root)?) as usize;
                writer.put(root - displacement + 4 + index * 2, &[0; 2]);
            }
        }
        if !changed {
            return Ok(None);
        }
        writer.align(16)?;
        let arena = writer.room(original.len())?;
        writer.put(arena, original);
        for (position, target) in keep {
            writer.link(position, arena + target)?;
        }
        Ok(Some(writer.bytes))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wk2_keeps_snowfall_slots_and_extended_conditions() {
        let hours = &WK2.tables["HourWeatherConditions"];
        assert_eq!(hours[15].as_ref().unwrap().name, "snowfallIntensity");
        assert_eq!(hours[16].as_ref().unwrap().name, "snowfallAmount");
        for name in [
            "FREEZING_RAIN",
            "HAIL",
            "SLEET",
            "SUN_SHOWERS",
            "SUN_FLURRIES",
            "ISOLATED_SHOWERS",
            "SCATTERED_SHOWERS",
            "ISOLATED_SNOW_SHOWERS",
            "SCATTERED_SNOW_SHOWERS",
        ] {
            assert!(
                WK2.enums["WeatherCondition"].values.contains_key(name),
                "{name}"
            );
        }
        for name in ["PRECIPITATION", "MIXED"] {
            assert!(WK2.enums["PrecipitationType"].values.contains_key(name));
        }
    }

    #[test]
    fn uuid_tables_require_a_sixteen_byte_vector() {
        for schema in [&*WK2, &*WK3] {
            let mut writer = Writer {
                schema,
                bytes: vec![0; 8],
                limit: 1024,
            };
            for invalid in [
                json!({}),
                json!({"bytes": vec![0; 15]}),
                json!({"bytes": vec![0; 17]}),
            ] {
                assert!(writer.table("UUID", &invalid, 0).is_err());
            }
            let id = json!({"bytes": vec![0; 16]});
            let position = writer.table("UUID", &id, 0).unwrap();
            let field = Table::read(&writer.bytes, position)
                .unwrap()
                .field(0, 4)
                .unwrap()
                .unwrap();
            let vector = offset(&writer.bytes, field).unwrap();
            let read = |bytes: &[u8]| {
                Reader {
                    schema,
                    bytes,
                    budget: MAX_NODES,
                }
                .table("UUID", position, 0)
            };
            assert_eq!(read(&writer.bytes).unwrap(), id);
            writer.put(vector, &15_u32.to_le_bytes());
            assert!(read(&writer.bytes).is_err());
        }
    }

    #[test]
    fn nonfinite_float_fields_are_rejected() {
        let nan = f32::NAN.to_le_bytes();
        assert!(scalar(&nan, 0, "float").is_err());
        assert!(scalar(&f32::INFINITY.to_le_bytes(), 0, "float").is_err());
    }

    #[test]
    fn wk3_overlay_preserves_opaque_roots_and_rejects_unknown_enum() {
        let original = include_bytes!("../tests/fixtures/wk3-aq.synthetic.bin");
        let weather = WeatherBuffer::new(original, 3).unwrap();
        let air = weather.get("airQuality").unwrap().unwrap();
        assert!(weather.overlay(&Map::new(), 8192).is_none());
        assert!(weather.get("currentWeather").is_err());
        let mut modified = air.clone();
        modified["index"] = json!(42);
        let changes = Map::from_iter([("airQuality".into(), modified)]);
        let overlay = weather.overlay(&changes, 8192).unwrap();
        assert!(overlay.ends_with(original));
        let parsed = WeatherBuffer::new(&overlay, 3).unwrap();
        assert_eq!(
            parsed.get("airQuality").unwrap().unwrap()["index"],
            json!(42)
        );
        for slot in [1, 2, 3, 4, 5, 9, 14, 17] {
            let old_ref = weather.root.field(slot, 4).unwrap().unwrap();
            let new_ref = parsed.root.field(slot, 4).unwrap().unwrap();
            assert_eq!(
                offset(original, old_ref).unwrap(),
                offset(&overlay, new_ref).unwrap() - (overlay.len() - original.len())
            );
        }
        let mut invalid = air;
        invalid["primaryPollutant"] = json!("unknown");
        assert!(
            weather
                .overlay(&Map::from_iter([("airQuality".into(), invalid)]), 8192)
                .is_none()
        );
    }

    #[test]
    fn present_unknown_enum_is_opaque_during_an_independent_product_update() {
        let mut original = include_bytes!("../tests/fixtures/wk3-weather.synthetic.bin").to_vec();
        let weather = WeatherBuffer::new(&original, 3).unwrap();
        let (slot, field) = weather.schema.lookup("currentWeather").unwrap();
        let table = offset(&original, weather.root.field(slot, 4).unwrap().unwrap()).unwrap();
        let conditions = weather.schema.tables[&field.ty]
            .iter()
            .position(|field| {
                field
                    .as_ref()
                    .is_some_and(|field| field.name == "conditionCode")
            })
            .unwrap();
        let reference = Table::read(&original, table)
            .unwrap()
            .field(conditions, 4)
            .unwrap()
            .unwrap();
        let vector = offset(&original, reference).unwrap();
        original[vector + 4] = 127;

        let weather = WeatherBuffer::new(&original, 3).unwrap();
        assert!(weather.get("currentWeather").is_err());
        let mut daily = weather.get("forecastDaily").unwrap().unwrap();
        daily["days"][0]["temperatureMax"] = json!(23);
        let change = Map::from_iter([("forecastDaily".to_owned(), daily)]);
        let overlay = weather.overlay(&change, 8192).unwrap();
        assert!(overlay.ends_with(&original));
        let decoded = WeatherBuffer::new(&overlay, 3).unwrap();
        assert!(decoded.get("currentWeather").is_err());
        assert_eq!(
            decoded.get("forecastDaily").unwrap().unwrap()["days"][0]["temperatureMax"].as_f64(),
            Some(23.0)
        );
    }
}
