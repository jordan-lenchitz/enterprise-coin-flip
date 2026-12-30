#![forbid(unsafe_code)]

use proc_macro::TokenStream;
use quote::quote;
use syn::parse::{Parse, ParseStream};
use syn::punctuated::Punctuated;
use syn::{Attribute, ItemFn, LitStr, MetaNameValue, Token, parse_macro_input};

fn is_valid_soc2_control(code: &str) -> bool {
    let rest = if let Some(r) = code.strip_prefix("CC") {
        r
    } else if let Some(r) = code.strip_prefix("PI") {
        r
    } else if let Some(r) = code
        .strip_prefix('A')
        .or_else(|| code.strip_prefix('C'))
        .or_else(|| code.strip_prefix('P'))
    {
        r
    } else {
        return false;
    };

    let Some((major, minor)) = rest.split_once('.') else {
        return false;
    };
    !major.is_empty()
        && !minor.is_empty()
        && major.bytes().all(|b| b.is_ascii_digit())
        && minor.bytes().all(|b| b.is_ascii_digit())
}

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
                "soc2" => {
                    if soc2.is_some() {
                        return Err(syn::Error::new_spanned(
                            &pair.path,
                            "duplicate `soc2` attribute on #[enterprise_audited]",
                        ));
                    }
                    let val = lit_str.value();
                    if !is_valid_soc2_control(&val) {
                        return Err(syn::Error::new_spanned(
                            lit_str,
                            format!(
                                "invalid SOC 2 Trust Services Criteria code `{val}`; expected e.g. `CC6.1`, `CC7.2`, `A1.2`, `PI1.4`, `C1.1`, or `P1.1`"
                            ),
                        ));
                    }
                    soc2 = Some(val);
                }
                "tier" => {
                    if tier.is_some() {
                        return Err(syn::Error::new_spanned(
                            &pair.path,
                            "duplicate `tier` attribute on #[enterprise_audited]",
                        ));
                    }
                    let val = lit_str.value();
                    if val.trim().is_empty() {
                        return Err(syn::Error::new_spanned(
                            lit_str,
                            "`tier` on #[enterprise_audited] must not be empty",
                        ));
                    }
                    tier = Some(val);
                }
                "description" => {
                    if description.is_some() {
                        return Err(syn::Error::new_spanned(
                            &pair.path,
                            "duplicate `description` attribute on #[enterprise_audited]",
                        ));
                    }
                    description = Some(lit_str.value());
                }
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
///
/// ```
/// # pub mod audit {
/// #     #[derive(Debug, Clone, Copy)]
/// #     pub struct AuditedEndpoint {
/// #         pub fn_name: &'static str,
/// #         pub method: &'static str,
/// #         pub path: &'static str,
/// #         pub soc2_control: &'static str,
/// #         pub policy_tier: &'static str,
/// #         pub description: &'static str,
/// #     }
/// #     inventory::collect!(AuditedEndpoint);
/// # }
/// use enterprise_macros::enterprise_audited;
///
/// #[enterprise_audited(soc2 = "CC6.1", tier = "qpu-gated", description = "demo flip")]
/// fn demo_flip() {}
///
/// fn main() {
///     let entries: Vec<_> = inventory::iter::<crate::audit::AuditedEndpoint>().collect();
///     assert_eq!(entries.len(), 1);
///     assert_eq!(entries[0].fn_name, "demo_flip");
///     assert_eq!(entries[0].soc2_control, "CC6.1");
///     assert_eq!(entries[0].policy_tier, "qpu-gated");
/// }
/// ```
///
/// Multiple endpoints can be registered in the same crate, and `description` is optional:
///
/// ```
/// # pub mod audit {
/// #     #[derive(Debug, Clone, Copy)]
/// #     pub struct AuditedEndpoint {
/// #         pub fn_name: &'static str,
/// #         pub method: &'static str,
/// #         pub path: &'static str,
/// #         pub soc2_control: &'static str,
/// #         pub policy_tier: &'static str,
/// #         pub description: &'static str,
/// #     }
/// #     inventory::collect!(AuditedEndpoint);
/// # }
/// use enterprise_macros::enterprise_audited;
///
/// #[enterprise_audited(soc2 = "CC6.1", tier = "qpu")]
/// fn first_handler() {}
///
/// #[enterprise_audited(soc2 = "CC7.2", tier = "public-verify")]
/// fn second_handler() {}
///
/// fn main() {
///     let mut names: Vec<_> = inventory::iter::<crate::audit::AuditedEndpoint>()
///         .map(|e| (e.fn_name, e.description))
///         .collect();
///     names.sort();
///     assert_eq!(names, vec![("first_handler", ""), ("second_handler", "")]);
/// }
/// ```
///
/// Omitting a required attribute such as `tier` is rejected at compile time:
///
/// ```compile_fail
/// use enterprise_macros::enterprise_audited;
///
/// #[enterprise_audited(soc2 = "CC6.1")]
/// fn missing_tier() {}
/// ```
///
/// Omitting `soc2` is also rejected at compile time:
///
/// ```compile_fail
/// use enterprise_macros::enterprise_audited;
///
/// #[enterprise_audited(tier = "qpu")]
/// fn missing_soc2() {}
/// ```
///
/// Unknown attribute keys are rejected at compile time:
///
/// ```compile_fail
/// use enterprise_macros::enterprise_audited;
///
/// #[enterprise_audited(soc2 = "CC6.1", tier = "qpu", unknown = "nope")]
/// fn unknown_key() {}
/// ```
///
/// Non-string literal values are rejected at compile time:
///
/// ```compile_fail
/// use enterprise_macros::enterprise_audited;
///
/// #[enterprise_audited(soc2 = 601, tier = "qpu")]
/// fn non_string_value() {}
/// ```
///
/// Invalid SOC 2 Trust Services Criteria codes are rejected at compile time:
///
/// ```compile_fail
/// use enterprise_macros::enterprise_audited;
///
/// #[enterprise_audited(soc2 = "YOLO", tier = "qpu")]
/// fn invalid_soc2_code() {}
/// ```
///
/// Duplicate attribute keys are rejected at compile time:
///
/// ```compile_fail
/// use enterprise_macros::enterprise_audited;
///
/// #[enterprise_audited(soc2 = "CC6.1", soc2 = "CC7.2", tier = "qpu")]
/// fn duplicate_soc2_key() {}
/// ```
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
        assert!(
            err.to_string()
                .contains("unknown enterprise_audited attribute `bogus`")
        );
    }

    #[test]
    fn rejects_invalid_soc2_codes_and_duplicates() {
        let err = syn::parse_str::<AuditArgs>(r#"soc2 = "NOT_A_CONTROL", tier = "qpu""#)
            .err()
            .expect("invalid SOC 2 code should fail");
        assert!(
            err.to_string()
                .contains("invalid SOC 2 Trust Services Criteria code")
        );

        let dup_err =
            syn::parse_str::<AuditArgs>(r#"soc2 = "CC6.1", soc2 = "CC7.2", tier = "qpu""#)
                .err()
                .expect("duplicate soc2 should fail");
        assert!(dup_err.to_string().contains("duplicate `soc2` attribute"));

        let empty_tier = syn::parse_str::<AuditArgs>(r#"soc2 = "A1.2", tier = "   ""#)
            .err()
            .expect("empty tier should fail");
        assert!(empty_tier.to_string().contains("must not be empty"));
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
