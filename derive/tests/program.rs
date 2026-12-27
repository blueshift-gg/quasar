//! Integration tests for `#[program]` and `#[instruction]` edge cases.
#![allow(unexpected_cfgs)]

use quasar_lang::prelude::*;

declare_id!("FaNXqQYPePivF3hVJ3ZdM74zzMa9P4QU7HX7t6RrDygg");

/// Accounts for the test instructions.
#[derive(Accounts)]
pub struct Greet {
    /// Signer account.
    pub user: Signer,
}

/// Accounts struct named `Vouched` must not be shadowed by generated items.
#[derive(Accounts)]
pub struct Vouched {
    /// Signer account.
    pub user: Signer,
}

/// A crate-root `helper` does not collide with `_my__prog_::helper` because
/// `#[program]` explicitly re-exports only instruction handlers.
fn helper() -> u8 {
    7
}

#[allow(non_snake_case)]
#[program]
mod _my__prog_ {
    use quasar_lang::prelude::*;

    #[allow(dead_code)]
    pub fn helper() -> u8 {
        42
    }

    #[cfg(false)]
    #[instruction(0)]
    pub fn disabled_first(_ctx: Ctx<super::Greet>) -> Result {
        Ok(())
    }

    #[quasar_lang::instruction(1)]
    pub fn greet(_ctx: Ctx<super::Greet>) -> Result {
        Ok(())
    }

    #[instruction(2)]
    pub fn r#move(_ctx: Ctx<super::Greet>) -> Result {
        Ok(())
    }

    #[instruction(3)]
    #[cfg(false)]
    pub fn disabled_after_attr(_ctx: Ctx<super::Greet>) -> Result {
        Ok(())
    }

    #[instruction(4)]
    pub fn check(_ctx: Ctx<super::Vouched>) -> Result {
        Ok(())
    }
}

#[test]
fn qualified_attr_raw_ident_cfg_underscores_and_explicit_exports() {
    // Program marker is a real nominal type implementing ProgramId.
    assert_eq!(<program::MyProg as quasar_lang::wrapper::ProgramId>::ID, ID);
    assert_eq!(helper(), 7);
    assert_eq!(_my__prog_::helper(), 42);

    let generated = idl();
    assert_eq!(generated.name, "_my__prog_");

    let names: Vec<&str> = generated.instructions.iter().map(|ix| ix.name).collect();
    assert_eq!(names, vec!["greet", "move", "check"]);

    let discs: Vec<&[u8]> = generated.instructions.iter().map(|ix| ix.discriminator).collect();
    assert_eq!(discs, vec![&[1u8][..], &[2u8][..], &[4u8][..]]);

    // Ensure client builders and elisions() work with relative types & `Vouched`.
    let ix = check::instruction(Address::default(), ());
    assert_eq!(ix.data, vec![4]);
    let _ = elisions();
}
