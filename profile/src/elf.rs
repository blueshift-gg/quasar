use {
    goblin::{
        elf::{Elf, Symtab, sym::STT_FUNC},
        strtab::Strtab,
    },
    std::path::Path,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DebugLevel {
    Dwarf,
    SymbolsOnly,
    Stripped,
}

pub(crate) struct Symbol {
    pub(crate) addr: u64,
    pub(crate) size: u64,
    pub(crate) name: String,
}

pub(crate) struct ElfInfo {
    pub(crate) text_offset: usize,
    pub(crate) text_size: usize,
    pub(crate) text_base_addr: u64,
    pub(crate) symbols: Vec<Symbol>,
    pub(crate) debug_level: DebugLevel,
}

const EM_BPF: u16 = 247;
const EM_SBF: u16 = 263;

pub(crate) fn load(mmap: &[u8], path: &Path) -> ElfInfo {
    let elf = Elf::parse(mmap).unwrap_or_else(|e| {
        eprintln!("Error: failed to parse ELF file {}: {}", path.display(), e);
        std::process::exit(1);
    });

    if elf.header.e_machine != EM_BPF && elf.header.e_machine != EM_SBF {
        eprintln!(
            "Error: not an SBF binary (e_machine = {}, expected {} or {})",
            elf.header.e_machine, EM_BPF, EM_SBF,
        );
        std::process::exit(1);
    }

    let text_sh = elf
        .section_headers
        .iter()
        .find(|sh| elf.shdr_strtab.get_at(sh.sh_name) == Some(".text"))
        .unwrap_or_else(|| {
            eprintln!("Error: no .text section found in ELF");
            std::process::exit(1);
        });

    let text_offset = text_sh.sh_offset as usize;
    let text_size = text_sh.sh_size as usize;
    let text_base_addr = text_sh.sh_addr;

    if text_size == 0 {
        eprintln!("Error: .text section is empty");
        std::process::exit(1);
    }

    let has_debug_info = elf
        .section_headers
        .iter()
        .any(|sh| elf.shdr_strtab.get_at(sh.sh_name) == Some(".debug_info"));

    let has_symtab =
        elf.section_headers.iter().any(|sh| sh.sh_type == goblin::elf::section_header::SHT_SYMTAB);

    let debug_level = if has_debug_info {
        DebugLevel::Dwarf
    } else if has_symtab || !elf.dynsyms.is_empty() {
        DebugLevel::SymbolsOnly
    } else {
        DebugLevel::Stripped
    };

    // Collect from .symtab first, fall back to .dynsym
    let mut symbols = function_symbols(&elf.syms, &elf.strtab);
    if symbols.is_empty() {
        symbols = function_symbols(&elf.dynsyms, &elf.dynstrtab);
    }

    symbols.sort_by_key(|s| s.addr);

    ElfInfo { text_offset, text_size, text_base_addr, symbols, debug_level }
}

fn function_symbols(symbols: &Symtab, names: &Strtab) -> Vec<Symbol> {
    symbols
        .iter()
        .filter(|sym| sym.st_type() == STT_FUNC && sym.st_size > 0)
        .filter_map(|sym| {
            let name = rustc_demangle::demangle(names.get_at(sym.st_name)?).to_string();
            Some(Symbol { addr: sym.st_value, size: sym.st_size, name })
        })
        .collect()
}
