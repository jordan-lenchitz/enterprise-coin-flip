#![forbid(unsafe_code)]

use proc_macro::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Attribute, ItemFn, LitStr, MetaNameValue, Token, parse_macro_input};

struct AuditArgs {
    soc2: String,
    tier: String,
    description: String,
}

impl Parse for AuditArgs {
    fn parse(input: ParseStream<'_>) -> syn::Result<Self> {
        let pairs = Punctuated::<MetaNameValue, Token![,]>::parse_terminated(input)?;
        let mut soc2: Option<String> = None;
        let mut tier: Option<String> = None;
        let mut description: Option<String> = None;

        for pair in pairs {
            let key = pair
                .path
                .get_ident()
                .ok_or_else(|| syn::Error::new_spanned(&pair.path, "expected identifier key"))?
                .to_string();

            let syn::Expr::Lit(syn::ExprLit {
                lit: syn::Lit::Str(lit_str),
                ..
            }) = &pair.value
            else {
                return Err(syn::Error::new_spanned(
                    &pair.value,
                    "expected string literal value",
                ));
            };

            match key.as_str() {
                "soc2" => soc2 = Some(lit_str.value()),
                "tier" => tier = Some(lit_str.value()),
                "description" => description = Some(lit_str.value()),
                other => {
                    return Err(syn::Error::new_spanned(
                        &pair.path,
                        format!(
                            "unknown enterprise_audited attribute `{other}`; expected `soc2`, `tier`, or `description`"
                        ),
                    ));
                }
            }
        }

        let soc2 = soc2.ok_or_else(|| {
            syn::Error::new(
                input.span(),
                "missing required `soc2 = \"...\"` attribute on #[enterprise_audited]",
            )
        })?;
        let tier = tier.ok_or_else(|| {
            syn::Error::new(
                input.span(),
                "missing required `tier = \"...\"` attribute on #[enterprise_audited]",
            )
        })?;

        Ok(Self {
            soc2,
            tier,
            description: description.unwrap_or_default(),
        })
    }
}

fn extract_route_info(attrs: &[Attribute]) -> (String, String) {
    const METHODS: &[(&str, &str)] = &[
        ("get", "GET"),
        ("post", "POST"),
        ("put", "PUT"),
        ("patch", "PATCH"),
        ("delete", "DELETE"),
    ];

    for attr in attrs {
        for &(ident, method) in METHODS {
            if attr.path().is_ident(ident)
                && let Ok(path_lit) = attr.parse_args::<LitStr>()
            {
                return (method.to_string(), path_lit.value());
            }
        }
    }

    ("INTERNAL".to_string(), "n/a".to_string())
}

/// Registers an Actix-web handler into the compile-time SOC 2 compliance matrix.
///
/// Place `#[enterprise_audited(...)]` *above* the Actix route attribute (`#[get(...)]` / `#[post(...)]`)
/// so the macro can automatically inspect the HTTP method and route path at compile time.
#[proc_macro_attribute]
pub fn enterprise_audited(args: TokenStream, input: TokenStream) -> TokenStream {
    let audit_args = parse_macro_input!(args as AuditArgs);
    let func = parse_macro_input!(input as ItemFn);

    let fn_name = func.sig.ident.to_string();
    let (method, path) = extract_route_info(&func.attrs);
    let soc2 = audit_args.soc2;
    let tier = audit_args.tier;
    let description = audit_args.description;

    let expanded = quote! {
        #func

        ::inventory::submit! {
            crate::audit::AuditedEndpoint {
                fn_name: #fn_name,
                method: #method,
                path: #path,
                soc2_control: #soc2,
                policy_tier: #tier,
                description: #description,
            }
        }
    };

    TokenStream::from(expanded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_valid_audit_args() {
        let parsed: AuditArgs = syn::parse_str(
            r#"soc2 = "CC6.1", tier = "qpu-gated", description = "Quantum flip endpoint""#,
        )
        .expect("valid attributes should parse");
        assert_eq!(parsed.soc2, "CC6.1");
        assert_eq!(parsed.tier, "qpu-gated");
        assert_eq!(parsed.description, "Quantum flip endpoint");
    }

    #[test]
    fn rejects_missing_required_fields() {
        let err = syn::parse_str::<AuditArgs>(r#"soc2 = "CC6.1""#)
            .err()
            .expect("missing tier should fail");
        assert!(err.to_string().contains("missing required `tier"));
    }

    #[test]
    fn rejects_unknown_attribute_keys() {
        let err = syn::parse_str::<AuditArgs>(r#"soc2 = "CC6.1", tier = "qpu", bogus = "x""#)
            .err()
            .expect("unknown key should fail");
        assert!(err.to_string().contains("unknown enterprise_audited attribute `bogus`"));
    }

    #[test]
    fn extracts_actix_route_attributes() {
        let func: ItemFn = syn::parse_str(
            r#"
            #[post("/flip")]
            pub async fn flip_coin() {}
            "#,
        )
        .unwrap();
        let (method, path) = extract_route_info(&func.attrs);
        assert_eq!(method, "POST");
        assert_eq!(path, "/flip");
    }
}
