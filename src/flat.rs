// SPDX-License-Identifier: Apache-2.0
// love4taylor adapted @nsnanocat/flatbuffer-root's FlatBufferRootProcessor.mjs
// and NSRingo/WeatherKit's src/class/WeatherKit.mjs for Rust.
use flatbuffers::{FlatBufferBuilder, WIPOffset};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use std::{collections::BTreeMap, sync::LazyLock};

// serde_json cannot hold a non-finite number. Keep this marker only
// in pending numeric fields so unmatched forecast rows are harmless.
pub(crate) const NAN_FIELD: &str = "NaN";

// Both WeatherKit SDK codecs enforce these per-product traversal limits.
const MAX_DEPTH: u8 = 48;
const MAX_ITEMS: usize = 8192;
const MAX_NODES: usize = 100_000;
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
    fn table(&mut self, name: &str, position: usize, depth: u8) -> WireResult<Value> {
        if depth > MAX_DEPTH {
            return Err(());
        }
        let table = Table::read(self.bytes, position)?;
        let fields = self.schema.tables.get(name).ok_or(())?;
        if table.count() > fields.len() {
            return Err(());
        }
        self.budget = self.budget.checked_sub(1).ok_or(())?;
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

type Offset = WIPOffset<flatbuffers::UnionWIPOffset>;

struct Writer<'a> {
    schema: &'a Schema,
    builder: FlatBufferBuilder<'static>,
    budget: usize,
}

impl<'a> Writer<'a> {
    fn encode(schema: &'a Schema, ty: &str, value: &Value) -> WireResult<Vec<u8>> {
        let mut writer = Self {
            schema,
            builder: FlatBufferBuilder::new(),
            budget: MAX_NODES,
        };
        let root = writer.table(ty, value, 0)?;
        writer.builder.finish_minimal(root);
        Ok(writer.builder.finished_data().to_vec())
    }

    fn table(&mut self, ty: &str, value: &Value, depth: u8) -> WireResult<Offset> {
        if depth > MAX_DEPTH {
            return Err(());
        }
        self.budget = self.budget.checked_sub(1).ok_or(())?;
        let object = value.as_object().ok_or(())?;
        validate_uuid(ty, object)?;
        let fields = self.schema.tables.get(ty).ok_or(())?;
        // The official codec builds children first, then writes slots in schema order.
        let mut slots = Vec::with_capacity(fields.len());
        for (index, field) in fields.iter().enumerate() {
            let Some(field) = field else { continue };
            let Some(value) = object.get(&field.name).filter(|v| !v.is_null()) else {
                continue;
            };
            let offset = if field.vector {
                Some(self.vector(&field.ty, value, depth)?)
            } else if matches!(self.schema.kind(&field.ty)?, Kind::Offset) {
                Some(self.reference(&field.ty, value, depth)?)
            } else {
                None
            };
            slots.push((slot_id(index)?, field, value, offset));
        }
        let start = self.builder.start_table();
        for (slot, field, value, offset) in slots {
            if let Some(offset) = offset {
                self.builder.push_slot_always(slot, offset);
            } else {
                self.scalar(slot, field, value)?;
            }
        }
        Ok(self.builder.end_table(start).as_union_value())
    }

    fn reference(&mut self, ty: &str, value: &Value, depth: u8) -> WireResult<Offset> {
        if ty == "string" {
            return Ok(self
                .builder
                .create_string(value.as_str().ok_or(())?)
                .as_union_value());
        }
        self.table(ty, value, depth + 1)
    }

    fn vector(&mut self, ty: &str, value: &Value, depth: u8) -> WireResult<Offset> {
        let entries = value.as_array().ok_or(())?;
        if entries.len() > MAX_ITEMS {
            return Err(());
        }
        match self.schema.kind(ty)? {
            Kind::Offset => {
                let offsets = entries
                    .iter()
                    .map(|item| self.reference(ty, item, depth))
                    .collect::<WireResult<Vec<_>>>()?;
                Ok(self.builder.create_vector(&offsets).as_union_value())
            }
            // WK2 and WK3 store UUID bytes and every Weather enum vector as ubytes.
            Kind::Byte => {
                let bytes = entries
                    .iter()
                    .map(|item| u8::try_from(self.integer(ty, item)?).map_err(|_| ()))
                    .collect::<WireResult<Vec<_>>>()?;
                Ok(self.builder.create_vector(&bytes).as_union_value())
            }
            _ => Err(()),
        }
    }

    fn integer(&self, ty: &str, value: &Value) -> WireResult<i64> {
        if let Some(enumeration) = self.schema.enums.get(ty) {
            return enumeration
                .values
                .get(value.as_str().ok_or(())?)
                .copied()
                .ok_or(());
        }
        let number = value.as_f64().ok_or(())?;
        if number.fract() != 0.0 {
            return Err(());
        }
        Ok(number as i64)
    }

    fn scalar(&mut self, slot: u16, field: &Field, value: &Value) -> WireResult<()> {
        let ty = field.ty.as_str();
        let storage = self
            .schema
            .enums
            .get(ty)
            .map_or(ty, |item| item.ty.as_str());
        macro_rules! integer {
            ($type:ty) => {{
                let number = <$type>::try_from(self.integer(ty, value)?).map_err(|_| ())?;
                if field.optional || number != 0 {
                    self.builder.push_slot_always(slot, number);
                }
            }};
        }
        match storage {
            "bool" => {
                let flag = value.as_bool().ok_or(())?;
                if field.optional || flag {
                    self.builder.push_slot_always(slot, flag);
                }
            }
            "byte" => integer!(i8),
            "ubyte" => integer!(u8),
            "short" => integer!(i16),
            "ushort" => integer!(u16),
            "int" => integer!(i32),
            "uint" => integer!(u32),
            "float" => {
                let number = value.as_f64().ok_or(())?;
                if number.abs() > f32::MAX as f64 {
                    return Err(());
                }
                if field.optional || number != 0.0 {
                    self.builder.push_slot_always(slot, number as f32);
                }
            }
            _ => return Err(()),
        }
        Ok(())
    }
}

fn slot_id(index: usize) -> WireResult<u16> {
    u16::try_from(4 + index * 2).map_err(|_| ())
}

// FlatBufferRootProcessor embeds each frame as a byte vector aligned to eight
// bytes. Rust's byte vector and root offset would otherwise only align to four.
fn align_frame(builder: &mut FlatBufferBuilder, size: usize) {
    let end = builder.unfinished_data().len() + size;
    let padding = end.next_multiple_of(8) - end;
    for _ in 0..padding {
        builder.push(0_u8);
    }
}

fn embed(builder: &mut FlatBufferBuilder, bytes: &[u8]) -> u32 {
    align_frame(builder, bytes.len());
    builder.create_vector(bytes).value() - 4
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

    pub fn overlay(&self, changes: &Map<String, Value>) -> Option<Vec<u8>> {
        self.try_overlay(changes).ok().flatten()
    }

    fn try_overlay(&self, changes: &Map<String, Value>) -> WireResult<Option<Vec<u8>>> {
        if changes.is_empty() {
            return Ok(None);
        }
        let original = self.root.data;
        let mut builder = FlatBufferBuilder::new();
        let mut original_frame = None;
        let mut slots = Vec::new();
        let mut changed = false;
        for index in 0..self.root.count().max(self.schema.root().len()) {
            let replacement = self
                .schema
                .root()
                .get(index)
                .and_then(Option::as_ref)
                .and_then(|field| {
                    let value = changes.get(&field.name)?;
                    Writer::encode(self.schema, &field.ty, value).ok()
                });
            // A failed product keeps its source slot. Unchanged slots share a
            // single frame, inserted only when the first such slot is reached.
            let (frame, position) = if let Some(bytes) = replacement {
                changed = true;
                (embed(&mut builder, &bytes), offset(&bytes, 0)?)
            } else if let Ok(position) = self.original_position(index) {
                let frame = *original_frame.get_or_insert_with(|| embed(&mut builder, original));
                (frame, position)
            } else {
                continue;
            };
            let target = frame
                .checked_sub(u32::try_from(position).map_err(|_| ())?)
                .ok_or(())?;
            slots.push((slot_id(index)?, Offset::new(target)));
        }
        if !changed {
            return Ok(None);
        }
        let start = builder.start_table();
        for (slot, target) in slots {
            builder.push_slot_always(slot, target);
        }
        let root = builder.end_table(start);
        align_frame(&mut builder, 4);
        builder.finish_minimal(root);
        Ok(Some(builder.finished_data().to_vec()))
    }

    fn original_position(&self, index: usize) -> WireResult<usize> {
        let field = self.root.field(index, 4)?.ok_or(())?;
        let position = offset(self.root.data, field)?;
        let table = Table::read(self.root.data, position)?;
        for slot in 0..table.count() {
            table.field(slot, 1)?;
        }
        Ok(position)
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
            for invalid in [
                json!({}),
                json!({"bytes": vec![0; 15]}),
                json!({"bytes": vec![0; 17]}),
            ] {
                assert!(Writer::encode(schema, "UUID", &invalid).is_err());
            }
            let id = json!({"bytes": vec![0; 16]});
            let mut bytes = Writer::encode(schema, "UUID", &id).unwrap();
            let position = offset(&bytes, 0).unwrap();
            let field = Table::read(&bytes, position)
                .unwrap()
                .field(0, 4)
                .unwrap()
                .unwrap();
            let vector = offset(&bytes, field).unwrap();
            let read = |bytes: &[u8]| {
                Reader {
                    schema,
                    bytes,
                    budget: MAX_NODES,
                }
                .table("UUID", position, 0)
            };
            assert_eq!(read(&bytes).unwrap(), id);
            bytes[vector..vector + 4].copy_from_slice(&15_u32.to_le_bytes());
            assert!(read(&bytes).is_err());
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
        assert!(weather.overlay(&Map::new()).is_none());
        assert!(weather.get("currentWeather").is_err());
        let mut modified = air.clone();
        modified["index"] = json!(42);
        let changes = Map::from_iter([("airQuality".into(), modified)]);
        let overlay = weather.overlay(&changes).unwrap();
        let arena = overlay
            .windows(original.len())
            .position(|bytes| bytes == original)
            .unwrap();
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
                offset(&overlay, new_ref).unwrap() - arena
            );
        }
        let mut invalid = air;
        invalid["primaryPollutant"] = json!("unknown");
        assert!(
            weather
                .overlay(&Map::from_iter([("airQuality".into(), invalid)]))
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
        let overlay = weather.overlay(&change).unwrap();
        let decoded = WeatherBuffer::new(&overlay, 3).unwrap();
        assert!(decoded.get("currentWeather").is_err());
        assert_eq!(
            decoded.get("forecastDaily").unwrap().unwrap()["days"][0]["temperatureMax"].as_f64(),
            Some(23.0)
        );
    }
}
