#![doc(
    html_logo_url = "https://github.com/compio-rs/compio-logo/raw/refs/heads/master/generated/colored-bold.svg"
)]
#![doc(
    html_favicon_url = "https://github.com/compio-rs/compio-logo/raw/refs/heads/master/generated/colored-bold.svg"
)]

mod item_fn;

mod main_fn;

use proc_macro::TokenStream;
use proc_macro_crate::{FoundCrate, crate_name};
use proc_macro2::{Ident, Span};
use quote::{ToTokens, quote};
use syn::parse_macro_input;

#[proc_macro_attribute]
pub fn main(args: TokenStream, item: TokenStream) -> TokenStream {
    parse_macro_input!(item as main_fn::CompioMain)
        .with_args(parse_macro_input!(args as item_fn::RawAttr))
        .into_token_stream()
        .into()
}

#[proc_macro_attribute]
pub fn test(args: TokenStream, item: TokenStream) -> TokenStream {
    parse_macro_input!(item as main_fn::CompioMain)
        .with_args(parse_macro_input!(args as item_fn::RawAttr))
        .with_test(true)
        .into_token_stream()
        .into()
}

/// The caller's dependency on one of `packages`, given as (package, library)
/// pairs: the upstream crate, then its interim `compio-dst` fork, whose library
/// keeps the upstream name. A dependency that is not renamed is reported under
/// its package name, so a fork is mapped back to its library name.
fn find_crate(packages: &[(&str, &str)]) -> Option<FoundCrate> {
    packages.iter().find_map(|&(package, lib)| {
        Some(match crate_name(package).ok()? {
            FoundCrate::Name(name) if name == package.replace('-', "_") => {
                FoundCrate::Name(lib.to_owned())
            }
            found => found,
        })
    })
}

const RUNTIME: &[(&str, &str)] = &[
    ("compio-runtime", "compio_runtime"),
    ("compio-dst-runtime", "compio_runtime"),
];
const DRIVER: &[(&str, &str)] = &[
    ("compio-driver", "compio_driver"),
    ("compio-dst-driver", "compio_driver"),
];
const UMBRELLA: &[(&str, &str)] = &[("compio", "compio"), ("compio-dst", "compio")];

fn retrieve_runtime_mod() -> proc_macro2::TokenStream {
    match find_crate(RUNTIME).ok_or(()) {
        Ok(FoundCrate::Itself) => quote!(crate),
        Ok(FoundCrate::Name(name)) => {
            let ident = Ident::new(&name, Span::call_site());
            quote!(::#ident)
        }
        Err(_) => match find_crate(UMBRELLA).ok_or(()) {
            Ok(FoundCrate::Itself) => quote!(crate::runtime),
            Ok(FoundCrate::Name(name)) => {
                let ident = Ident::new(&name, Span::call_site());
                quote!(::#ident::runtime)
            }
            Err(_) => panic!("Cannot find compio or compio_runtime."),
        },
    }
}

fn retrieve_driver_mod() -> proc_macro2::TokenStream {
    match find_crate(DRIVER).ok_or(()) {
        Ok(FoundCrate::Itself) => quote!(crate),
        Ok(FoundCrate::Name(name)) => {
            let ident = Ident::new(&name, Span::call_site());
            quote!(::#ident)
        }
        Err(_) => match find_crate(UMBRELLA).ok_or(()) {
            Ok(FoundCrate::Itself) => quote!(crate::driver),
            Ok(FoundCrate::Name(name)) => {
                let ident = Ident::new(&name, Span::call_site());
                quote!(::#ident::driver)
            }
            Err(_) => {
                let ident = Ident::new("compio_driver", Span::call_site());
                quote!(::#ident)
            }
        },
    }
}
