//! GNU symbol version records use the same halfwords and words on ELF32 and
//! ELF64. Only the enclosing dynamic tags use the native address width.
use super::{Object, Result, Sym};
use std::collections::HashMap;
use std::mem::size_of;

const HIDDEN: u16 = 0x8000;

#[derive(Default)]
pub(super) struct Tags {
    pub versym: Option<usize>,
    pub verdef: Option<usize>,
    pub verdefnum: usize,
    pub verneed: Option<usize>,
    pub verneednum: usize,
}

#[derive(Default)]
pub(super) struct Versions {
    versym: Option<usize>,
    // Indices are local to an ELF object. Compare version names across DSOs.
    names: HashMap<u16, String>,
    providers: HashMap<u16, usize>,
    exports: HashMap<String, HashMap<String, usize>>,
}

fn advance(base: usize, delta: u32, minimum: usize) -> Result<usize> {
    if (delta as usize) < minimum {
        return Err("invalid ELF version record offset".into());
    }
    base.checked_add(delta as usize)
        .ok_or_else(|| "ELF version record overflow".into())
}

impl Object {
    fn version_record<const N: usize>(&self, address: usize) -> Result<[u32; N]> {
        let record = self.table::<[u32; N]>(address, size_of::<[u32; N]>())?;
        Ok(unsafe { record.read() })
    }

    fn record_name(&mut self, id: u16, offset: u32) -> Result<()> {
        let name = unsafe { self.string(offset as usize)? }.to_owned();
        if self.versions.names.insert(id & !HIDDEN, name).is_some() {
            return Err(format!("{}: duplicate version index {id}", self.name));
        }
        Ok(())
    }

    pub(super) fn read_versions(&mut self, tags: Tags) -> Result<()> {
        self.versions.versym = tags.versym;
        if tags.versym.is_none() {
            return Ok(());
        }
        // vd_aux points to the definition's name, followed by any parents.
        let mut def = tags.verdef;
        for i in 0..tags.verdefnum {
            let base = def.ok_or("missing DT_VERDEF")?;
            let [header, index_count, _, aux, next] = self.version_record(base)?;
            if header as u16 != 1 || index_count >> 16 == 0 {
                return Err(format!("{}: invalid Verdef", self.name));
            }
            let [name, _] = self.version_record(advance(base, aux, 20)?)?;
            self.record_name(index_count as u16, name)?;
            if i + 1 < tags.verdefnum {
                def = Some(advance(base, next, 20)?);
            }
        }
        // Each DT_NEEDED provider can supply several required versions.
        let mut need = tags.verneed;
        for i in 0..tags.verneednum {
            let base = need.ok_or("missing DT_VERNEED")?;
            let [header, file, aux, next] = self.version_record(base)?;
            let count = header >> 16;
            if header as u16 != 1 || count == 0 {
                return Err(format!("{}: invalid Verneed", self.name));
            }
            let mut entry = advance(base, aux, 16)?;
            for j in 0..count {
                let [_, flags_other, name, following] = self.version_record(entry)?;
                let id = (flags_other >> 16) as u16 & !HIDDEN;
                self.record_name(id, name)?;
                self.versions.providers.insert(id, file as usize);
                if j + 1 < count {
                    entry = advance(entry, following, 16)?;
                }
            }
            if i + 1 < tags.verneednum {
                need = Some(advance(base, next, 16)?);
            }
        }
        Ok(())
    }

    fn version_id(&self, index: usize) -> Result<u16> {
        let Some(base) = self.versions.versym else {
            return Ok(1);
        };
        // Import-only DSOs may have more symbols than the GNU hash covers.
        let address = index
            .checked_mul(2)
            .and_then(|n| base.checked_add(n))
            .ok_or("ELF version index overflow")?;
        Ok(unsafe { *self.table::<u16>(address, 2)? })
    }

    fn version_name(&self, id: u16) -> Result<Option<&str>> {
        let index = id & !HIDDEN;
        if index <= 1 {
            return Ok(None);
        }
        self.versions
            .names
            .get(&index)
            .map(|name| Some(name.as_str()))
            .ok_or_else(|| format!("{}: unknown symbol version {index}", self.name))
    }

    fn symbol_version_id(&self, symbol: &Sym) -> Result<u16> {
        let offset = (symbol as *const Sym as usize)
            .checked_sub(self.symtab as usize)
            .ok_or("invalid dynamic symbol pointer")?;
        self.version_id(offset / size_of::<Sym>())
    }

    pub(super) fn symbol_version(&self, symbol: &Sym) -> Result<Option<&str>> {
        self.version_name(self.symbol_version_id(symbol)?)
    }

    pub(super) fn version_provider(&self, symbol: &Sym) -> Result<Option<&str>> {
        let id = self.symbol_version_id(symbol)? & !HIDDEN;
        self.versions
            .providers
            .get(&id)
            .map(|&offset| unsafe { self.string(offset) })
            .transpose()
    }

    pub(super) fn index_export(&mut self, name: String, index: usize) -> Result<()> {
        let id = self.version_id(index)?;
        if let Some(version) = self.version_name(id)? {
            self.versions
                .exports
                .entry(version.to_owned())
                .or_default()
                .entry(name.clone())
                .or_insert(index);
        }
        // foo@OLD is not a candidate for dlsym("foo"); foo@@NEW is.
        if id != 0 && id & HIDDEN == 0 {
            self.exports.entry(name).or_insert(index);
        }
        Ok(())
    }

    pub(super) fn export(&self, name: &str, version: Option<&str>) -> Option<*const Sym> {
        let exports = match version {
            Some(version) => self.versions.exports.get(version)?,
            None => &self.exports,
        };
        let index = *exports.get(name)?;
        Some(unsafe { self.symtab.add(index) })
    }
}
