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

#[allow(non_snake_case)]
#[program]
mod _my__prog_ {
    use super::*;

    #[cfg(false)]
    #[instruction(0)]
    pub fn disabled_first(_ctx: Ctx<Greet>) -> Result {
        Ok(())
    }

    #[quasar_lang::instruction(1)]
    pub fn greet(_ctx: Ctx<Greet>) -> Result {
        Ok(())
    }

    #[instruction(2)]
    pub fn r#move(_ctx: Ctx<Greet>) -> Result {
        Ok(())
    }

    #[instruction(3)]
    #[cfg(false)]
    pub fn disabled_after_attr(_ctx: Ctx<Greet>) -> Result {
        Ok(())
    }
}

#[test]
fn qualified_attr_raw_ident_cfg_and_underscores() {
    // Program marker type strips leading/repeated/trailing underscores.
    let _: core::marker::PhantomData<program::MyProg> = core::marker::PhantomData;

    let generated = idl();
    assert_eq!(generated.name, "_my__prog_");

    let names: Vec<&str> = generated.instructions.iter().map(|ix| ix.name).collect();
    assert_eq!(names, vec!["greet", "move"]);

    let discs: Vec<&[u8]> = generated.instructions.iter().map(|ix| ix.discriminator).collect();
    assert_eq!(discs, vec![&[1u8][..], &[2u8][..]]);

    // Ensure elisions() also works with cfg-gated and raw-ident handlers.
    let _ = elisions();
}
