//! `#[instruction(n)]` on a handler, and `#[program]` on the module of them.

use proc_macro2::{Span, TokenStream};
use quote::quote;
use syn::{
    Attribute, Error, FnArg, GenericArgument, Ident, Item, ItemFn, ItemMod, PathArguments, Result,
    Type, Visibility, ext::IdentExt,
};

/// Standalone `#[instruction(..)]` outside a `#[program]` module is rejected:
/// `#[program]` expands its handlers directly so each instruction's CPI
/// signature names the program's real marker type.
pub fn instruction(_args: TokenStream, handler: ItemFn) -> Result<TokenStream> {
    Err(Error::new_spanned(
        &handler.sig.ident,
        "`#[instruction(..)]` handlers must be inside a `#[program]` module",
    ))
}

/// Expands one `#[instruction(..)]` handler inside `#[program]`: the handler
/// as written (with `#[instruction(..)]` stripped), and beside it an
/// uninhabited type of the same name implementing `Vouches` and `Instruction`,
/// with its discriminator, its CPI helper naming `program`, and its host
/// instruction builder.
fn expand_instruction(
    handler: &ItemFn,
    discriminator: &[u8],
    accounts: &Type,
    data: &Type,
    program: &TokenStream,
) -> TokenStream {
    let name = &handler.sig.ident;
    let raw_name = name.unraw().to_string();
    let vis = &handler.vis;
    let cfgs: Vec<_> = handler_cfgs(handler).collect();
    let width = discriminator.len();
    let size = quote!({ #width + <#data as ::quasar_lang::data::InstructionData>::SIZE });
    let doc =
        format!(" The `{raw_name}` instruction: its discriminator, and how to build or call it.");
    let vouches = crate::vouch::expand(handler, name);

    quote! {
        // Inlined into the dispatch: each instruction's code runs in one
        // function, which lets the optimizer see across the loads and the
        // handler (measured on the benchmark).
        #[inline(always)]
        #handler

        #[doc = #doc]
        #(#cfgs)*
        #[allow(non_camel_case_types)]
        #vis enum #name {}

        #(#cfgs)*
        #vouches

        #(#cfgs)*
        impl ::quasar_lang::context::Instruction for #name {
            type Accounts = #accounts;
            type Data = #data;
            const NAME: &'static str = #raw_name;
            const DISCRIMINATOR: &'static [u8] = &[#(#discriminator),*];
        }

        #(#cfgs)*
        impl #name {
            /// This instruction's discriminator.
            pub const DISCRIMINATOR: [u8; #width] = [#(#discriminator),*];

            /// Calls it from another program, with the accounts in the order
            /// its accounts struct declares them.
            pub fn cpi<'a, const N: usize>(
                program: &'a ::quasar_lang::wrapper::Program<#program>,
                accounts: [::quasar_lang::cpi::CpiAccount<'a>; N],
                data: #data,
            ) -> ::quasar_lang::cpi::Cpi<'a, #program, N, #size> {
                let data = ::quasar_lang::data::encode(&Self::DISCRIMINATOR, &data);
                ::quasar_lang::cpi::Cpi::new(program, accounts, data)
            }
        }

        ::quasar_lang::host_only! {
            #(#cfgs)*
            impl #name {
                /// The instruction, for a client or a test.
                pub fn instruction(
                    accounts: <#accounts as ::quasar_lang::client::ClientAccounts>::Keys,
                    data: #data,
                ) -> ::quasar_lang::client::Instruction {
                    ::quasar_lang::client::instruction::<Self>(crate::ID, accounts, &data)
                }
            }
        }
    }
}

/// The `A` and `D` of a handler's `ctx: Ctx<A>` or `ctx: Ctx<A, D>`.
fn context_types(handler: &ItemFn) -> Result<(Type, Type)> {
    let wrong = || {
        Error::new_spanned(
            &handler.sig,
            "an instruction takes one argument, `Ctx<Accounts>` or `Ctx<Accounts, Data>`",
        )
    };
    let mut inputs = handler.sig.inputs.iter();
    let (Some(FnArg::Typed(ctx)), None) = (inputs.next(), inputs.next()) else {
        return Err(wrong());
    };
    let Type::Path(path) = &*ctx.ty else { return Err(wrong()) };
    let segment =
        path.path.segments.last().filter(|segment| segment.ident == "Ctx").ok_or_else(wrong)?;
    let PathArguments::AngleBracketed(generics) = &segment.arguments else { return Err(wrong()) };
    let mut types = generics.args.iter().map(|arg| match arg {
        GenericArgument::Type(ty) => Ok(ty.clone()),
        _ => Err(wrong()),
    });
    match (types.next(), types.next(), types.next()) {
        (Some(accounts), None, None) => Ok((accounts?, syn::parse_quote!(()))),
        (Some(accounts), Some(data), None) => Ok((accounts?, data?)),
        _ => Err(wrong()),
    }
}

/// `#[program] mod name { .. }`: expands every `#[instruction(n)]` handler
/// inside the module, re-exports each handler at the crate root, defines the
/// program's marker type for callers, and emits the IDL and entrypoint.
pub fn program(args: TokenStream, module: ItemMod) -> Result<TokenStream> {
    if !args.is_empty() {
        return Err(Error::new_spanned(args, "`#[program]` takes no arguments"));
    }
    let Some((_, items)) = module.content else {
        return Err(Error::new_spanned(
            &module,
            "`#[program]` needs a module with a body: `mod name { .. }`",
        ));
    };
    let mod_attrs = &module.attrs;
    let mod_vis = &module.vis;
    let name = &module.ident;
    let prog_name = name.unraw().to_string();
    if prog_name == "program" {
        return Err(Error::new_spanned(
            name,
            "`#[program]` emits `pub mod program`, so the module itself cannot be named `program`",
        ));
    }
    let camel = camel_case(&prog_name);
    let program = syn::parse_str::<Ident>(&camel).map_err(|_| {
        Error::new_spanned(
            name,
            "a program module name must produce a valid type identifier in CamelCase",
        )
    })?;
    let program_ty = quote!(crate::program::#program);
    reject_nested_instructions(&items)?;

    let mut expanded_items: Vec<TokenStream> = Vec::with_capacity(items.len());
    let mut handler_idents: Vec<Ident> = Vec::new();
    let mut handler_cfgs_list: Vec<Vec<Attribute>> = Vec::new();
    // Each discriminator, and the handler it belongs to.
    let mut seen: Vec<(Vec<u8>, Ident)> = Vec::new();
    for item in items {
        let Item::Fn(mut handler) = item else {
            expanded_items.push(quote!(#item));
            continue;
        };
        let mut positions = handler
            .attrs
            .iter()
            .enumerate()
            .filter(|(_, attr)| is_instruction_attr(attr))
            .map(|(index, _)| index);
        let Some(index) = positions.next() else {
            expanded_items.push(quote!(#handler));
            continue;
        };
        if let Some(extra_index) = positions.next() {
            return Err(Error::new_spanned(
                &handler.attrs[extra_index],
                "a handler has at most one `#[instruction(..)]` attribute",
            ));
        }
        let attr = handler.attrs.remove(index);
        let discriminator = attr.parse_args_with(crate::account::parse_discriminator)?;
        let (accounts, data) = context_types(&handler)?;
        let handler_name = handler.sig.ident.clone();
        let raw_handler = handler_name.unraw().to_string();
        if matches!(raw_handler.as_str(), "program" | "idl" | "elisions") {
            return Err(Error::new_spanned(
                &handler_name,
                format!(
                    "a handler cannot be named `{raw_handler}` because `#[program]` defines `{raw_handler}` at the crate root"
                ),
            ));
        }
        if let Some((first, _)) = seen.first()
            && first.len() != discriminator.len()
        {
            return Err(Error::new_spanned(
                attr,
                "every instruction's discriminator has the same number of bytes",
            ));
        }
        if let Some((_, other)) = seen.iter().find(|(bytes, _)| *bytes == discriminator) {
            return Err(Error::new_spanned(
                attr,
                format!("discriminator {discriminator:?} is already `{other}`'s"),
            ));
        }
        if !matches!(handler.vis, Visibility::Public(_)) {
            return Err(Error::new_spanned(
                &handler_name,
                "a handler is `pub`, so clients and other programs can build its instruction",
            ));
        }
        expanded_items.push(expand_instruction(
            &handler,
            &discriminator,
            &accounts,
            &data,
            &program_ty,
        ));
        seen.push((discriminator, handler_name.clone()));
        handler_cfgs_list.push(handler_cfgs(&handler).cloned().collect());
        handler_idents.push(handler_name);
    }
    let Some((first_disc, _)) = seen.first() else {
        return Err(Error::new_spanned(
            name,
            "a program has at least one `#[instruction(n)]` handler",
        ));
    };
    let disc_width = first_disc.len();
    let cfgs: Vec<&[Attribute]> = handler_cfgs_list.iter().map(Vec::as_slice).collect();
    let handlers: Vec<TokenStream> =
        handler_idents.iter().map(|handler| quote!(#name::#handler)).collect();
    let cursor = Ident::new("cursor", Span::mixed_site());
    let data = Ident::new("data", Span::mixed_site());

    Ok(quote! {
        #(#mod_attrs)*
        #mod_vis mod #name {
            #(#expanded_items)*
        }

        #(
            #(#cfgs)*
            pub use #name::#handler_idents;
        )*

        /// This program, for `Program<program::Name>` in a program calling it.
        pub mod program {
            /// Marker type for this program's address.
            pub struct #program;

            impl ::quasar_lang::wrapper::ProgramId for #program {
                const ID: ::quasar_lang::Address = crate::ID;
            }
        }

        const _: () = ::quasar_lang::account::one_width(&[
            #(
                #(#cfgs)*
                <#handlers as ::quasar_lang::context::Instruction>::FIELDS,
            )*
        ]);

        ::quasar_lang::host_only! {
            /// This program's interface, from the constants it dispatches on.
            pub fn idl() -> ::quasar_lang::client::Idl {
                ::quasar_lang::client::Idl::new(
                    crate::ID,
                    #prog_name,
                    [
                        #(
                            #(#cfgs)*
                            ::quasar_lang::client::idl_entry::<#handlers>(),
                        )*
                    ],
                )
            }
            #[test]
            fn __quasar_emit_idl() {
                ::quasar_lang::client::emit_idl(&idl());
            }
            /// Each check an instruction leaves to a call it always makes,
            /// one per line: `instruction.account: check`.
            pub fn elisions() -> ::quasar_lang::client::String {
                ::quasar_lang::client::elisions([
                    #(
                        #(#cfgs)*
                        ::quasar_lang::client::elided_entry::<#handlers>(),
                    )*
                ])
            }
        }

        // A program that calls this one depends on it with the `no-entrypoint`
        // feature, so it links only one entrypoint. The feature need not be
        // declared by programs nobody calls.
        #[allow(unexpected_cfgs)]
        const _: () = {
            ::quasar_lang::export_entrypoint! {
                /// # Safety
                /// Called only by the runtime, with its serialized input and, in r2,
                /// the instruction data.
                #[cfg(not(feature = "no-entrypoint"))]
                pub unsafe extern "C" fn entrypoint(input: *mut u8, data: *const u8) -> u64 {
                    fn dispatch(
                        discriminator: [u8; #disc_width],
                        #data: &[u8],
                        #cursor: ::quasar_lang::input::Cursor,
                    ) -> ::quasar_lang::Result {
                        match discriminator {
                            #(
                                #(#cfgs)*
                                #handlers::DISCRIMINATOR => ::quasar_lang::context::run::<#handlers, _>(#cursor, #data, #handlers),
                            )*
                            _ => ::core::result::Result::Err(::quasar_lang::ProgramError::InvalidInstructionData),
                        }
                    }
                    // SAFETY: forwarded from this function's contract.
                    unsafe { ::quasar_lang::context::entrypoint(input, data, &crate::ID, dispatch) }
                }
            }
        };
    })
}

/// Matches `#[instruction(..)]` and qualified forms like `#[quasar_lang::instruction(..)]`.
fn is_instruction_attr(attr: &Attribute) -> bool {
    attr.path().segments.last().is_some_and(|segment| segment.ident == "instruction")
}

/// `#[cfg(..)]` attributes on a handler, forwarded to its generated items and references.
fn handler_cfgs(handler: &ItemFn) -> impl Iterator<Item = &Attribute> {
    handler.attrs.iter().filter(|attr| attr.path().is_ident("cfg"))
}

/// Rejects `#[instruction(..)]` handlers nested inside submodules of `#[program]`,
/// which would otherwise compile their companion but never be dispatched.
fn reject_nested_instructions(items: &[Item]) -> Result<()> {
    for item in items {
        let Item::Mod(submod) = item else { continue };
        let Some((_, subitems)) = &submod.content else { continue };
        for subitem in subitems {
            if let Item::Fn(handler) = subitem
                && let Some(attr) = handler.attrs.iter().find(|attr| is_instruction_attr(attr))
            {
                return Err(Error::new_spanned(
                    attr,
                    "`#[instruction(..)]` handlers must be directly inside the `#[program]` module",
                ));
            }
        }
        reject_nested_instructions(subitems)?;
    }
    Ok(())
}

/// `callee` to `Callee`, `quasar_vault` to `QuasarVault`, `_my__vault_` to `MyVault`.
fn camel_case(name: &str) -> String {
    name.split('_')
        .filter(|word| !word.is_empty())
        .filter_map(|word| {
            let mut chars = word.chars();
            chars.next().map(|first| first.to_ascii_uppercase().to_string() + chars.as_str())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::camel_case;

    #[test]
    fn camel_case_handles_underscores() {
        assert_eq!(camel_case("callee"), "Callee");
        assert_eq!(camel_case("quasar_vault"), "QuasarVault");
        assert_eq!(camel_case("_leading"), "Leading");
        assert_eq!(camel_case("trailing_"), "Trailing");
        assert_eq!(camel_case("my__vault"), "MyVault");
        assert_eq!(camel_case("___"), "");
    }
}
