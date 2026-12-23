use ogos_core::*;

use proc_macro2::*;
use quote::*;
use std::collections::{HashMap, HashSet};
use syn::{
    parse::*,
    *
};

struct ChangelingRels(Vec<TokenStream>);
impl ToTokens for ChangelingRels {
    fn to_tokens(&self, token_stream: &mut TokenStream) {
        token_stream.append_all(&self.0);
    }
}

struct LocVarIdents(HashSet<Ident>);
impl ToTokens for LocVarIdents {
    fn to_tokens(&self, token_stream: &mut TokenStream) {
        token_stream.append_separated(&self.0, Punct::new(',', Spacing::Alone));
    }
}

struct LocalRels {
    err_loc_ty: Type,
    loc_var_ty: Type,
    loc_var_changeling: Ident,
    loc_var_idents: LocVarIdents,
    rels: HashMap<Ident, Vec<Ident>>
}
impl Parse for LocalRels {
    fn parse(input: ParseStream) -> Result<Self> {
        let mut loc_var_idents = LocVarIdents(HashSet::<Ident>::new());
        let mut rels = HashMap::<Ident, Vec<Ident>>::new();

        let err_loc_ty = input.parse::<Type>()?;
        input.parse::<Token![,]>()?;

        let loc_var_ty = input.parse::<Type>()?;
        input.parse::<Token![,]>()?;

        let loc_var_changeling = input.parse::<Ident>()?;
        input.parse::<Token![,]>()?;

        while let Ok(into) = input.parse::<Ident>() {
            loc_var_idents.0.insert(into.clone()); // Catch all intos as enum vars

            let froms = input.parse::<Token![=]>()
                .and_then(|_| {
                    let braced;
                    _ = braced!(braced in input);

                    let froms = braced.parse_terminated(Ident::parse, Token![,])?;
                    let froms = froms.into_iter().collect::<Vec<_>>();

                    for from in froms.iter() {
                        loc_var_idents.0.insert(from.clone()); // Catch all froms as enum vars
                    }

                    Ok(froms)
                })
                .unwrap_or_default();

            rels.insert(into, froms);

            if input.peek(Token![,]) {
                _ = input.parse::<Token![,]>();
            }
        }

        Ok(
            Self {
                err_loc_ty,
                loc_var_ty,
                loc_var_changeling,
                loc_var_idents,
                rels
            }
        )
    }
}

struct TransRels {
    err_loc_ty: Type,
    loc_var_ty: Type,
    rels: HashMap<Ident, HashSet<Ident>>
}
impl ToTokens for TransRels {
    fn to_tokens(&self, token_stream: &mut TokenStream) {
        let mut ts = Vec::new();

        for (into, froms) in self.rels.iter() {
            for from in froms.iter() {
                let Self {
                    err_loc_ty,
                    loc_var_ty,
                    ..
                } = &self;
                let from_body = from_body();

                ts.push(
                    quote! {
                        impl From<#err_loc_ty<{ #loc_var_ty::#from as u32 }>> for #err_loc_ty<{ #loc_var_ty::#into as u32 }> {
                            #[track_caller]
                            fn from(value: #err_loc_ty<{ #loc_var_ty::#from as u32 }>) -> Self {
                                #from_body
                            }
                        }
                    }
                );
            }
        }

        token_stream.append_all(ts);
    }
}

fn from_body() -> TokenStream {
    quote! {
        Self {
            var: value.var,
            msg: value.msg,
            trail: {
                let loc = Loc {
                    file: panic::Location::caller().file(),
                    line: panic::Location::caller().line()
                };

                match value.trail {
                    Some(mut trail) => {
                        trail.push(loc);

                        Some(trail)
                    },
                    None => Some(vec![loc])
                }
            },
            x: value.x
        }
    }
}

fn rec(intos: &mut Vec<Ident>, froms: &[Ident], local_rels: &HashMap<Ident, Vec<Ident>>, trans_rels: &mut HashMap::<Ident, HashSet<Ident>>) {
    for from in froms.iter() {
        for into in intos.iter() { // Form rels for all intos that have come higher up
            trans_rels.entry(into.clone())
                .and_modify(|froms| {
                    froms.insert(from.clone());
                })
                .or_insert(HashSet::<Ident>::from([from.clone()]));
        }

        let deeper_froms = local_rels.get(from).unwrap();
        if !deeper_froms.is_empty() {
            intos.push(from.clone());
            rec(intos, deeper_froms, local_rels, trans_rels);
            intos.pop();
        }
    }
}

#[proc_macro]
pub fn err_loc_sets(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let LocalRels {
        err_loc_ty,
        loc_var_ty,
        loc_var_changeling,
        loc_var_idents,
        rels: local_rels,
    } = parse_macro_input!(input as LocalRels);

    // Build From impls from local rels
    let mut trans_rels = TransRels {
        err_loc_ty: err_loc_ty.clone(),
        loc_var_ty: loc_var_ty.clone(),
        rels: HashMap::<Ident, HashSet<Ident>>::new(),
    };
    for (into, froms) in local_rels.iter() {
        let mut intos = vec![into.clone()];
        rec(&mut intos, froms, &local_rels, &mut trans_rels.rels);
    }

    // Quote From impls for changeling
    let changeling_rels = ChangelingRels(
        {
            let from_body = from_body();

            loc_var_idents.0.iter()
                .map(|loc_var_ident| {
                    quote! {
                        impl From<#err_loc_ty<{ #loc_var_ty::#loc_var_ident as u32 }>> for #err_loc_ty<{ #loc_var_ty::#loc_var_changeling as u32 }> {
                            #[track_caller]
                            fn from(value: #err_loc_ty<{ #loc_var_ty::#loc_var_ident as u32 }>) -> Self {
                                #from_body
                            }
                        }
                        impl From<#err_loc_ty<{ #loc_var_ty::#loc_var_changeling as u32 }>> for #err_loc_ty<{ #loc_var_ty::#loc_var_ident as u32 }> {
                            #[track_caller]
                            fn from(value: #err_loc_ty<{ #loc_var_ty::#loc_var_changeling as u32 }>) -> Self {
                                #from_body
                            }
                        }
                    }
                })
                .collect::<Vec<_>>()
        }
    );

    quote! {
        // stringify! {
            #[repr(u32)]
            pub enum #loc_var_ty {
                #loc_var_changeling,
                #loc_var_idents
            }

            #changeling_rels
            #trans_rels
        // }
    }
    .into()
}

const ERR_DUPLICATE_ATTRIBUTE: &str = "Duplicate attribute";
const ERR_ENUMS_ONLY: &str = "Only enums are supported";
const ERR_PATH_FORM_NAME_VALUE: &str = "Path must be of the form 'name = \"value\"'";
const ERR_PATH_FORM_SUFFIX: &str = "Path must be of the form 'suffix(...)'";
const ERR_REGULAR_STRUCTS: &str = "Struct must be regular";
const ERR_STRUCTS_ONLY: &str = "Only structs are supported";

#[proc_macro_derive(FieldCount)]
pub fn field_count(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    invoke!(-> Result<_> {
        let struct_ident = &input.ident;
        let (impl_generics, ty_generics, _) = input.generics.split_for_impl();

        let field_count = match &input.data {
            Data::Struct(struct_data) => struct_data.fields.len(),
            _ => return Err(Error::new_spanned(input, ERR_STRUCTS_ONLY))
        };

        Ok(quote! {
            impl #impl_generics #struct_ident #ty_generics {
                pub const FIELD_COUNT: usize = #field_count;
            }
        })
    })
    .unwrap_or_else(Error::into_compile_error)
    .into()
}

#[proc_macro_derive(FieldIter, attributes(field_iter))]
pub fn field_iter(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    invoke!(-> Result<_> {
        let struct_ident = &input.ident;
        let (impl_generics, ty_generics, _) = input.generics.split_for_impl();

        let fields = match &input.data {
            Data::Struct(struct_data) => match &struct_data.fields {
                Fields::Named(named_fields) => named_fields,
                _ => return Err(Error::new_spanned(input, ERR_REGULAR_STRUCTS))
            },
            _ => return Err(Error::new_spanned(input, ERR_STRUCTS_ONLY))
        };

        let valid_fields = fields.named.iter()
            .filter(|field| field.attrs.iter().any(|attr| attr.path().get_ident().is_some_and(|ident| ident == "field_iter")))
            .collect::<Vec<_>>();
        shadow!(valid_fields if valid_fields.is_empty() => fields.named.iter().collect::<Vec<_>>());

        let field_ty = &valid_fields[0].ty;
        let field_count = valid_fields.len();
        let field_idents = valid_fields.iter().map(|field| &field.ident).collect::<Vec<_>>();

        Ok(quote! {
            impl #impl_generics #struct_ident #ty_generics {
                pub const FIELD_COUNT: usize = #field_count;

                pub fn fields(&self) -> Arr<&#field_ty, #field_count> {
                    Arr([
                        #(&self.#field_idents),*
                    ])
                }

                pub fn fields_mut(&mut self) -> Arr<&mut #field_ty, #field_count> {
                    Arr([
                        #(&mut self.#field_idents),*
                    ])
                }

                pub fn iter(&self) -> impl Iterator<Item = &#field_ty> {
                    [
                        #(&self.#field_idents),*
                    ]
                    .into_iter()
                }

                pub fn iter_mut(&mut self) -> impl Iterator<Item = &mut #field_ty> {
                    [
                        #(&mut self.#field_idents),*
                    ]
                    .into_iter()
                }
            }
        })
    })
    .unwrap_or_else(Error::into_compile_error)
    .into()
}

#[proc_macro_derive(FieldVisit, attributes(field_visit))]
pub fn field_visit(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    invoke!(-> Result<_> {
        let struct_ident = &input.ident;
        let (impl_generics, ty_generics, _) = input.generics.split_for_impl();

        let mut annotated_field_idents: HashMap<Ident, (Vec<_>, HashSet<_>)> = HashMap::new();

        match &input.data {
            Data::Struct(struct_data) => match &struct_data.fields {
                Fields::Named(named_fields) => for field in &named_fields.named {
                    for attr in field.attrs.iter()
                        .filter(|attr| attr.path().get_ident().is_some_and(|ident| ident == "field_visit"))
                    {
                        if let Meta::NameValue(nv) = &attr.meta &&
                            let Expr::Lit(ExprLit { lit, .. }) = &nv.value &&
                            let Lit::Str(lit_str) = lit
                        {
                            let method_name = lit_str.value();
                            let method_ident = parse_str::<Ident>(&method_name)?;
                            let field_ident = field.ident.as_ref().unwrap();
                            let field_ty = &field.ty;

                            annotated_field_idents.entry(method_ident)
                                .and_modify(|(field_idents, field_tys)| {
                                    field_idents.push(field_ident);
                                    field_tys.insert(field_ty);
                                })
                                .or_insert((
                                    vec![field_ident],
                                    HashSet::from([field_ty])
                                ));
                        } else {
                            return Err(Error::new_spanned(named_fields, ERR_PATH_FORM_NAME_VALUE))
                        }
                    }
                },
                _ => return Err(Error::new_spanned(&struct_data.fields, ERR_REGULAR_STRUCTS))
            },
            _ => return Err(Error::new_spanned(input, ERR_STRUCTS_ONLY))
        }

        let method_impls_iter = annotated_field_idents.into_iter()
            .map(|(method_ident, (field_idents, field_tys))| {
                let field_tys = field_tys.iter();

                quote! {
                    fn #method_ident<V>(&mut self, mut visitor: V) where
                        V: #(FieldVisitor<#field_tys>)+*
                    {
                        #(visitor.visit(&mut self.#field_idents);)*
                    }
                }
            });

        Ok(quote! {
            impl #impl_generics #struct_ident #ty_generics {
                #(#method_impls_iter)*
            }
        })
    })
    .unwrap_or_else(Error::into_compile_error)
    .into()
}

#[proc_macro_derive(VarLabels, attributes(var_labels))]
pub fn var_labels(input: proc_macro::TokenStream) -> proc_macro::TokenStream {
    let input = parse_macro_input!(input as DeriveInput);

    invoke!(-> Result<_> {
        let enum_ident = &input.ident;
        let (impl_generics, ty_generics, _) = input.generics.split_for_impl();

        let variant_idents = match &input.data {
            Data::Enum(enum_data) => enum_data.variants.iter()
                .map(|variant| &variant.ident)
                .collect::<Vec<_>>(),
            _ => return Err(Error::new_spanned(input, ERR_ENUMS_ONLY))
        };
        let variant_count = variant_idents.len();

        let mut named_suffixes = HashMap::new();

        for attr in input.attrs.iter()
            .filter(|attr| attr.path().is_ident("var_labels"))
        {
            attr.parse_nested_meta(|meta| {
                if !meta.path.is_ident("suffix") {
                    return Err(meta.error(ERR_PATH_FORM_SUFFIX))
                }

                meta.parse_nested_meta(|meta| {
                    let name = meta.path.get_ident().ok_or_else(|| meta.error(ERR_PATH_FORM_NAME_VALUE))?;
                    let name = parse_str::<Ident>(&name.to_string().to_uppercase())?;
                    let suffix = meta.value().map_err(|_| meta.error(ERR_PATH_FORM_NAME_VALUE))?.parse::<LitStr>()?;

                    if named_suffixes.insert(name, suffix).is_some() {
                        return Err(meta.error(ERR_DUPLICATE_ATTRIBUTE))
                    }

                    Ok(())
                })?;

                Ok(())
            })?;
        }

        let variant_names = variant_idents.iter()
            .map(|variant_ident| variant_ident.to_string());
        let const_labels = quote! {
            pub const LABELS: [&'static str; #variant_count] = [
                #(#variant_names),*
            ];
        };

        let suffixed_const_labels = named_suffixes.iter()
            .map(|(name, suffix)| {
                let suffixed_variant_names = variant_idents.iter()
                    .map(|variant_ident| {
                        let mut variant_name = variant_ident.to_string();
                        variant_name.push(':');

                        LitStr::new(&variant_name, suffix.span())
                    });

                quote! {
                    pub const #name: [&'static str; #variant_count] = [
                        #(#suffixed_variant_names),*
                    ];
                }
            });

        Ok(quote! {
            impl #impl_generics #enum_ident #ty_generics {
                #const_labels

                #(#suffixed_const_labels)*
            }
        })
    })
    .unwrap_or_else(Error::into_compile_error)
    .into()
}
