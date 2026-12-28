//! Columnar measurement tables. Each file starts with a JSON header that names
//! every column and unit, followed by little-endian values one column at a
//! time, so another program can read it without this crate.
//!
//! Layout: `SSTAB1\n`, u32 header length, header JSON padded with spaces to an
//! eight-byte boundary, f64 row times when the header says `irregular`, then
//! one f32 array per column. Missing readings are NaN.
use super::dsp::{quantile, r, sorted};
use anyhow::{Context, Result, ensure};
use serde_json::{Map, Value, json};
use std::{fs, ops::Range, path::Path};

const MAGIC: &[u8; 7] = b"SSTAB1\n";

#[derive(Clone, Debug)]
pub struct Column {
    pub name: String,
    pub unit: String,
    pub values: Vec<f32>,
}
/// Row `i` covers `start + i*step` up to the next row, unless explicit times
/// are present. Times are seconds on the presentation clock of the media.
#[derive(Clone, Debug)]
pub struct Table {
    pub name: String,
    pub start: f64,
    pub step: f64,
    pub times: Option<Vec<f64>>,
    pub columns: Vec<Column>,
}
impl Table {
    pub fn new(name: &str, start: f64, step: f64) -> Self {
        Self { name: name.into(), start, step, times: None, columns: Vec::new() }
    }
    pub fn events(name: &str, times: Vec<f64>) -> Self {
        Self { name: name.into(), start: times.first().copied().unwrap_or(0.), step: 0., times: Some(times), columns: Vec::new() }
    }
    pub fn with(mut self, name: impl Into<String>, unit: &str, values: Vec<f32>) -> Self {
        self.push(name, unit, values);
        self
    }
    pub fn push(&mut self, name: impl Into<String>, unit: &str, values: Vec<f32>) {
        let name = name.into();
        debug_assert!(self.columns.is_empty() || values.len() == self.rows(), "{name}");
        self.columns.push(Column { name, unit: unit.into(), values });
    }
    pub fn rows(&self) -> usize {
        self.columns.first().map(|c| c.values.len()).or_else(|| self.times.as_ref().map(Vec::len)).unwrap_or(0)
    }
    pub fn time(&self, row: usize) -> f64 {
        match &self.times {
            Some(t) => t.get(row).copied().unwrap_or(f64::NAN),
            None => self.start + row as f64 * self.step,
        }
    }
    pub fn find(&self, name: &str) -> Option<&[f32]> {
        self.columns.iter().find(|c| c.name == name).map(|c| c.values.as_slice())
    }
    pub fn get(&self, name: &str) -> &[f32] {
        self.find(name).unwrap_or(&[])
    }
    /// Rows whose start lies in a half-open time range.
    pub fn range(&self, start: f64, end: f64) -> Range<usize> {
        match &self.times {
            Some(t) => t.partition_point(|x| *x < start - 1e-9)..t.partition_point(|x| *x < end - 1e-9),
            None => {
                let at = |s: f64| (((s - self.start) / self.step - 1e-6).ceil().max(0.) as usize).min(self.rows());
                let a = at(start);
                a..at(end).max(a)
            }
        }
    }
    pub fn row_at(&self, seconds: f64) -> usize {
        let last = self.rows().saturating_sub(1);
        match &self.times {
            Some(t) => t.partition_point(|x| *x <= seconds + 1e-9).saturating_sub(1).min(last),
            None => (((seconds - self.start) / self.step + 1e-6).max(0.) as usize).min(last),
        }
    }
    /// Distribution of every column inside a time range.
    pub fn describe(&self, start: f64, end: f64) -> Value {
        let rows = self.range(start, end);
        let mut out = Map::new();
        for c in &self.columns {
            let s = sorted(&c.values[rows.clone()]);
            if s.is_empty() {
                continue;
            }
            out.insert(
                c.name.clone(),
                json!({"unit": c.unit, "min": r(s[0] as f64, 3), "median": r(quantile(&s, 0.5), 3),
                    "p95": r(quantile(&s, 0.95), 3), "max": r(s[s.len() - 1] as f64, 3)}),
            );
        }
        Value::Object(out)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let rows = self.rows();
        ensure!(self.columns.iter().all(|c| c.values.len() == rows) && self.times.as_ref().is_none_or(|t| t.len() == rows), "Table {} has uneven columns", self.name);
        let columns: Vec<_> = self.columns.iter().map(|c| json!({"name": c.name, "unit": c.unit})).collect();
        let mut head = serde_json::to_vec(&json!({
            "schema": "soundcli/table/1", "name": self.name, "rows": rows,
            "startSeconds": self.start, "stepSeconds": self.step,
            "irregular": self.times.is_some(), "columns": columns,
        }))?;
        while !(MAGIC.len() + 4 + head.len()).is_multiple_of(8) {
            head.push(b' ');
        }
        let mut out = Vec::with_capacity(16 + head.len() + rows * 4 * (self.columns.len() + 2));
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(head.len() as u32).to_le_bytes());
        out.extend_from_slice(&head);
        for t in self.times.iter().flatten() {
            out.extend_from_slice(&t.to_le_bytes());
        }
        for c in &self.columns {
            for v in &c.values {
                out.extend_from_slice(&v.to_le_bytes());
            }
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        Ok(fs::write(path, out)?)
    }
    pub fn load(path: &Path) -> Result<Self> {
        let raw = fs::read(path).with_context(|| format!("Read table {}", path.display()))?;
        ensure!(raw.len() > 11 && &raw[..7] == MAGIC, "{} is not an audition table", path.display());
        let n = u32::from_le_bytes(raw[7..11].try_into()?) as usize;
        let head: Value = serde_json::from_slice(raw.get(11..11 + n).context("Short table")?)?;
        let rows = head["rows"].as_u64().context("Table without rows")? as usize;
        let mut at = 11 + n;
        let mut take = |len: usize| -> Result<&[u8]> {
            let part = raw.get(at..at + len).context("Table ends early")?;
            at += len;
            Ok(part)
        };
        let times = if head["irregular"] == true { Some(take(rows * 8)?.chunks_exact(8).map(|b| f64::from_le_bytes(b.try_into().unwrap())).collect()) } else { None };
        let columns = head["columns"]
            .as_array()
            .context("Table without columns")?
            .iter()
            .map(|c| {
                Ok(Column {
                    name: c["name"].as_str().context("Unnamed column")?.into(),
                    unit: c["unit"].as_str().unwrap_or("").into(),
                    values: take(rows * 4)?.chunks_exact(4).map(|b| f32::from_le_bytes(b.try_into().unwrap())).collect(),
                })
            })
            .collect::<Result<_>>()?;
        Ok(Self {
            name: head["name"].as_str().unwrap_or("").into(),
            start: head["startSeconds"].as_f64().unwrap_or(0.),
            step: head["stepSeconds"].as_f64().unwrap_or(0.),
            times,
            columns,
        })
    }
    /// Plain CSV with units in the heading. Missing readings are empty cells.
    pub fn csv(&self, path: &Path) -> Result<()> {
        use std::fmt::Write;
        let mut out = String::from("seconds");
        for c in &self.columns {
            write!(out, ",{}", c.name)?;
            if !c.unit.is_empty() {
                write!(out, " ({})", c.unit)?;
            }
        }
        out.push('\n');
        for i in 0..self.rows() {
            write!(out, "{:.4}", self.time(i))?;
            for c in &self.columns {
                let v = c.values[i];
                if v.is_finite() {
                    write!(out, ",{}", (v as f64 * 1e4).round() / 1e4 + 0.)?;
                } else {
                    out.push(',');
                }
            }
            out.push('\n');
        }
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        Ok(fs::write(path, out)?)
    }
}

/// One JSON object per line, for streaming readers and line tools.
pub fn jsonl(path: &Path, rows: &[Value]) -> Result<()> {
    let mut out = String::new();
    for row in rows {
        out.push_str(&serde_json::to_string(row)?);
        out.push('\n');
    }
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    Ok(fs::write(path, out)?)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tables_round_trip_and_select_by_time() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let t = Table::new("levels", 0.02, 0.01).with("rms", "dBFS", (0..500).map(|i| -(i as f32)).collect()).with(
            "odd",
            "",
            (0..500).map(|i| if i % 2 == 0 { f32::NAN } else { 1. }).collect(),
        );
        let p = dir.path().join("a/levels.tbl");
        t.save(&p)?;
        let u = Table::load(&p)?;
        assert_eq!((u.rows(), u.columns.len()), (500, 2));
        assert_eq!(u.get("rms"), t.get("rms"));
        assert!(u.get("odd")[0].is_nan() && u.get("absent").is_empty());
        assert_eq!(u.range(0.02, 0.05), 0..3);
        assert_eq!(u.range(-5., 0.0201), 0..1);
        assert_eq!(u.range(900., 901.), 500..500);
        assert_eq!(u.row_at(0.0355), 1);
        let e = Table::events("cuts", vec![0., 1.5, 1.5417, 9.]).with("score", "", vec![1.; 4]);
        e.save(&p)?;
        let e = Table::load(&p)?;
        assert_eq!(e.range(1.5, 9.), 1..3);
        assert_eq!(e.row_at(1.6), 2);
        t.csv(&dir.path().join("x.csv"))?;
        let text = fs::read_to_string(dir.path().join("x.csv"))?;
        assert!(text.starts_with("seconds,rms (dBFS),odd\n0.0200,0,\n0.0300,-1,1\n"), "{text:.80}");
        Ok(())
    }
}
