//! Public Store descriptions. The Game Pass catalogue says nothing about the
//! current account's subscription or its right to install a particular title.

use std::collections::{BTreeMap, HashSet};
use std::time::{Duration, Instant};

use anyhow::{ensure, Result};
use heronite_data::xbox::valid_product_id;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use url::Url;

use crate::live::http::{Http, Net, Request};

const PC_GAMES: &str = "fdd9e2a7-0fee-49f6-ad69-4354098401ff";
const STORE: &str = "https://displaycatalog.mp.microsoft.com/v7.0/products";
// A hundred full Store descriptions average 6 MiB. Leave headroom under
// ureq's 10 MiB response limit and reuse the connection between batches.
const BATCH: usize = 64;

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Product {
    pub id: String,
    pub name: String,
    pub cover: Option<String>,
    pub bytes: Option<u64>,
}

pub fn game_pass(market: &str, language: &str) -> Result<Vec<Product>> {
    let http = Net::default();
    let url =
        Url::parse_with_params("https://catalog.gamepass.com/sigls/v2", [("id", PC_GAMES), ("language", language), ("market", market)])?;
    let rows: Vec<Value> = serde_json::from_str(&get(&http, url)?)?;
    // The first row describes the list itself, the rest each name one product.
    ensure!(rows.first().is_some_and(|r| r["siglId"] == PC_GAMES), "Unexpected Game Pass catalogue");
    let ids: Vec<_> = rows.iter().filter_map(|r| r["id"].as_str()).filter(|id| valid_product_id(id)).map(str::to_owned).collect();
    ensure!(!ids.is_empty(), "Empty Game Pass catalogue");
    resolve(&http, ids, market, language)
}

pub fn products(ids: Vec<String>, market: &str, language: &str) -> Result<Vec<Product>> {
    resolve(&Net::default(), ids, market, language)
}

fn get(http: &dyn Http, url: Url) -> Result<String> {
    let (status, text) = http.send(Request::get(url.as_str(), Vec::new()))?;
    ensure!(status == 200, "Xbox catalogue returned HTTP {status}");
    Ok(text)
}

fn resolve(http: &dyn Http, mut ids: Vec<String>, market: &str, language: &str) -> Result<Vec<Product>> {
    let start = Instant::now();
    let languages = format!("{language},en-us,neutral");
    let mut seen = HashSet::new();
    let mut games = BTreeMap::new();
    // Editions like Minecraft: Java & Bedrock have no package of their own.
    // Follow up to two levels of bundles, returning each installable ID once.
    for _ in 0..=2 {
        ids.retain_mut(|id| {
            id.make_ascii_uppercase();
            valid_product_id(id) && seen.insert(id.clone())
        });
        ensure!(seen.len() <= 2048, "Too many Xbox catalogue entries");
        if ids.is_empty() {
            break;
        }
        let mut children = Vec::new();
        for batch in ids.chunks(BATCH) {
            ensure!(start.elapsed() < Duration::from_secs(60), "Xbox catalogue request timed out");
            let url = Url::parse_with_params(STORE, [("bigIds", batch.join(",").as_str()), ("market", market), ("languages", &languages)])?;
            let body = get(http, url)?;
            let reply: Reply<'_> = serde_json::from_str(&body)?;
            // A retired product with missing fields must not discard the rest of the batch.
            for raw in reply.products {
                let Ok(mut item) = serde_json::from_str::<Item>(raw.get()) else { continue };
                item.product_id.make_ascii_uppercase();
                if !batch.contains(&item.product_id) {
                    continue;
                }
                if let Some(game) = item.game() {
                    games.insert(game.id.clone(), game);
                } else if ["Game", "Bundle"].iter().any(|kind| item.product_kind.eq_ignore_ascii_case(kind)) {
                    item.children(&mut children);
                }
            }
        }
        ids = children;
    }
    let mut games: Vec<_> = games.into_values().collect();
    games.sort_by_cached_key(|g| g.name.to_lowercase());
    Ok(games)
}

// Borrow each product from the response. Only decode one at a time and
// skip descriptions, ratings, prices and videos.
#[derive(Deserialize)]
struct Reply<'a> {
    #[serde(rename = "Products", borrow)]
    products: Vec<&'a serde_json::value::RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Item {
    product_id: String,
    product_kind: String,
    localized_properties: Vec<Localized>,
    display_sku_availabilities: Vec<Offer>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Localized {
    product_title: String,
    images: Option<Vec<Image>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Image {
    image_purpose: Option<String>,
    uri: Option<String>,
}

#[derive(Deserialize)]
struct Offer {
    #[serde(rename = "Sku")]
    sku: Sku,
}

#[derive(Deserialize)]
struct Sku {
    #[serde(rename = "Properties")]
    properties: Value,
}

fn array(v: &Value) -> &[Value] {
    v.as_array().map_or(&[], Vec::as_slice)
}

fn text_eq(value: &Value, expected: &str) -> bool {
    value.as_str().is_some_and(|s| s.eq_ignore_ascii_case(expected))
}

impl Item {
    fn game(&self) -> Option<Product> {
        let text = self.localized_properties.first()?;
        let name = text.product_title.trim();
        if !self.product_kind.eq_ignore_ascii_case("Game") || name.is_empty() || name.len() > 512 || name.chars().any(char::is_control) {
            return None;
        }
        // Match Xodus get_content_id. The CLI accepts a product ID, not a
        // package choice, so a later x64 package cannot replace its first pick.
        let package = ["Windows.Desktop", "Windows.Universal"].into_iter().find_map(|platform| {
            self.display_sku_availabilities
                .iter()
                .flat_map(|s| array(&s.sku.properties["Packages"]))
                .find(|p| array(&p["PlatformDependencies"]).iter().any(|d| text_eq(&d["PlatformName"], platform)))
        })?;
        if !text_eq(&package["PackageFormat"], "MSIXVC")
            || !array(&package["Architectures"]).iter().any(|a| text_eq(a, "x64") || text_eq(a, "x86"))
        {
            return None;
        }
        let bytes = package["MaxDownloadSizeInBytes"].as_u64().filter(|b| *b > 0);
        let cover = text.images.as_deref().and_then(cover);
        Some(Product { id: self.product_id.clone(), name: name.to_owned(), cover, bytes })
    }

    fn children(&self, out: &mut Vec<String>) {
        for offer in &self.display_sku_availabilities {
            let bundled = &offer.sku.properties["BundledSkus"];
            // Some editions encode the array itself as a JSON string.
            let decoded = bundled.as_str().and_then(|s| serde_json::from_str(s).ok());
            let rows = array(decoded.as_ref().unwrap_or(bundled));
            out.extend(rows.iter().filter_map(|r| r["BigId"].as_str()).filter(|id| valid_product_id(id)).map(str::to_owned));
        }
    }
}

fn cover(images: &[Image]) -> Option<String> {
    for purpose in ["Poster", "BrandedKeyArt", "BoxArt", "Logo", "Screenshot"] {
        for raw in images.iter().filter(|i| i.image_purpose.as_deref() == Some(purpose)).filter_map(|i| i.uri.as_deref()) {
            let raw = raw.strip_prefix("https:").unwrap_or(raw);
            if raw.len() > 2048 || !raw.starts_with("//") {
                continue;
            }
            let Ok(mut url) = Url::parse(&format!("https:{raw}")) else { continue };
            if matches!(url.host_str(), Some("store-images.s-microsoft.com" | "store-images.microsoft.com"))
                && url.username().is_empty()
                && url.password().is_none()
                && url.port().is_none()
                && url.path().starts_with("/image/")
            {
                url.set_query(Some("w=600"));
                url.set_fragment(None);
                return Some(url.into());
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::live::http::Fake;
    use serde_json::json;

    #[test]
    fn follows_a_store_edition_once_and_keeps_only_the_pc_game() {
        let edition = json!({"Products":[{"ProductId":"9NXP44L49SHJ","ProductKind":"Game","LocalizedProperties":[],
        "DisplaySkuAvailabilities":[{"Sku":{"Properties":{"Packages":null,"BundledSkus":[
            {"BigId":"9NBLGGH2JHXJ"},{"BigId":"9NXP44L49SHJ"},{"BigId":"../unsafe"},{"BigId":"9NBLGGH2JHXJ"}
        ]}}}]}]});
        let package = |platform: &str, size: u64| {
            json!({"PackageFormat":"MSIXVC","Architectures":["x64"],
            "PlatformDependencies":[{"PlatformName":platform}],"MaxDownloadSizeInBytes":size})
        };
        let game = json!({"Products":[null,{"LocalizedProperties":null},{"ProductId":"9NBLGGH2JHXJ","ProductKind":"Game",
        "LocalizedProperties":[{"ProductTitle":"Minecraft for Windows","Images":[
            {"ImagePurpose":"Poster","Uri":"//store-images.microsoft.com.evil.invalid/image/bad"},
            {"ImagePurpose":"BoxArt","Uri":"//store-images.s-microsoft.com/image/game"}
        ]}],"DisplaySkuAvailabilities":[{"Sku":{"Properties":{"Packages":[
            package("Windows.Xbox", 200),package("Windows.Universal", 300),package("Windows.Desktop", 100),
            package("Windows.Desktop", 100),package("Windows.Desktop", 400)
        ]}}}]}]});
        let http = Fake::new(&[(200, &edition.to_string()), (200, &game.to_string())]);
        let result = resolve(&http, vec!["9nxp44l49shj".into()], "BR", "pt-br").unwrap();
        assert_eq!(result.len(), 1);
        assert_eq!(result[0].id, "9NBLGGH2JHXJ");
        assert_eq!(result[0].bytes, Some(100));
        assert_eq!(result[0].cover.as_deref(), Some("https://store-images.s-microsoft.com/image/game?w=600"));
        let requests = http.sent();
        assert_eq!(requests.len(), 2);
        assert!(requests.iter().all(|r| r.headers.is_empty()));
        assert!(requests[1].url.contains("bigIds=9NBLGGH2JHXJ&market=BR"));
    }

    #[test]
    fn malformed_and_unsupported_rows_do_not_hide_a_universal_pc_game() {
        let item = |id: &str, format: &str, arch: &str, platform: &str| {
            json!({"ProductId":id,"ProductKind":"game","LocalizedProperties":[{"ProductTitle":"Example"}],
            "DisplaySkuAvailabilities":[{"Sku":{"Properties":{"Packages":[{
                "PackageFormat":format,"Architectures":[arch],"PlatformDependencies":[{"PlatformName":platform}]
            }]}}}]})
        };
        let mut mixed = item("000000000005", "MSIXVC", "arm64", "Windows.Desktop");
        let next = item("000000000005", "MSIXVC", "x64", "Windows.Desktop");
        mixed["DisplaySkuAvailabilities"].as_array_mut().unwrap().push(next["DisplaySkuAvailabilities"][0].clone());
        let reply = json!({"Products":[
            {"ProductId":"000000000001","ProductKind":"Game","LocalizedProperties":null},
            item("000000000002", "MSIXVC", "x64", "Windows.Xbox"),
            item("00000000000a", "msixvc", "X86", "windows.universal"),
            item("000000000003", "MSIXVC", "arm64", "Windows.Desktop"),
            item("000000000004", "AppxBundle", "x64", "Windows.Universal"),
            mixed
        ]});
        let http = Fake::new(&[(200, &reply.to_string())]);
        let ids = array(&reply["Products"]).iter().map(|p| p["ProductId"].as_str().unwrap().to_owned()).collect();
        let games = resolve(&http, ids, "DE", "de").unwrap();
        assert_eq!(games.len(), 1);
        assert_eq!(games[0].id, "00000000000A");
        assert_eq!(games[0].bytes, None);
    }
}
