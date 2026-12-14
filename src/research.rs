use std::io::{Read, Write};
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use url::Url;

use crate::library::ResearchMetadata;

const MAX_RESPONSE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_PDF_BYTES: u64 = 40 * 1024 * 1024;

pub fn resolve(identifier: &str) -> Result<ResearchMetadata> {
    let identifier = identifier.trim();
    let doi = strip_identifier_prefix(identifier, &["https://doi.org/", "doi:"]);
    if doi.starts_with("10.") {
        return resolve_doi(doi);
    }
    let arxiv = strip_identifier_prefix(identifier, &["https://arxiv.org/abs/", "arxiv:"]);
    if valid_arxiv_id(arxiv) {
        return resolve_arxiv(arxiv);
    }
    bail!("Provide a DOI registered with Crossref or an arXiv identifier")
}

pub fn resolve_with_pdf(
    identifier: &str,
) -> Result<(ResearchMetadata, Option<tempfile::NamedTempFile>)> {
    let mut metadata = resolve(identifier)?;
    let Some(url) = open_pdf_url(&metadata.identifier) else {
        return Ok((metadata, None));
    };
    let Ok(bytes) = fetch_limited(&url, MAX_PDF_BYTES, "application/pdf") else {
        return Ok((metadata, None));
    };
    if !bytes.starts_with(b"%PDF-") {
        return Ok((metadata, None));
    }
    let mut attachment = tempfile::Builder::new().suffix(".pdf").tempfile()?;
    attachment
        .write_all(&bytes)
        .context("Save the downloaded PDF")?;
    metadata.source_url = url.into();
    Ok((metadata, Some(attachment)))
}

fn open_pdf_url(identifier: &str) -> Option<Url> {
    let doi = identifier.strip_prefix("doi:10.1371/journal.")?;
    let (journal, article) = doi.split_once('.')?;
    if !digits(article) {
        return None;
    }
    // PLOS documents this endpoint for individual open-access PDF downloads.
    // Construct it from the resolved identifier; never follow arbitrary metadata URLs.
    let journal = match journal {
        "pone" => "plosone",
        "pbio" => "plosbiology",
        "pmed" => "plosmedicine",
        "pgen" => "plosgenetics",
        "pcbi" => "ploscompbiol",
        "ppat" => "plospathogens",
        "pntd" => "plosntds",
        _ => return None,
    };
    let mut url = Url::parse(&format!("https://journals.plos.org/{journal}/article/file")).ok()?;
    url.query_pairs_mut()
        .append_pair("id", identifier.strip_prefix("doi:")?)
        .append_pair("type", "printable");
    Some(url)
}

fn strip_identifier_prefix<'a>(identifier: &'a str, prefixes: &[&str]) -> &'a str {
    for prefix in prefixes {
        if identifier
            .get(..prefix.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(prefix))
        {
            return identifier[prefix.len()..].trim();
        }
    }
    identifier
}

fn resolve_doi(doi: &str) -> Result<ResearchMetadata> {
    let (registrant, suffix) = doi.split_once('/').context("A DOI must include a slash")?;
    ensure!(
        digits(&registrant[3..])
            && !suffix.is_empty()
            && doi.len() <= 1024
            && !doi.chars().any(|c| c.is_whitespace() || c.is_control()),
        "Invalid DOI"
    );
    let mut url = Url::parse("https://api.crossref.org/works/")?;
    url.path_segments_mut()
        .expect("Crossref URL is hierarchical")
        .pop_if_empty()
        .push(doi);
    let bytes = fetch(&url).context("Resolve Crossref DOI")?;
    parse_crossref(&bytes, doi)
}

#[derive(Deserialize)]
struct CrossrefResponse {
    message: CrossrefWork,
}

#[derive(Deserialize)]
struct CrossrefWork {
    #[serde(rename = "DOI")]
    doi: String,
    #[serde(default)]
    title: Vec<String>,
    #[serde(default)]
    author: Vec<CrossrefAuthor>,
    published: Option<CrossrefDate>,
    issued: Option<CrossrefDate>,
}

#[derive(Deserialize)]
struct CrossrefAuthor {
    name: Option<String>,
    given: Option<String>,
    family: Option<String>,
}

#[derive(Deserialize)]
struct CrossrefDate {
    #[serde(rename = "date-parts")]
    date_parts: Vec<Vec<Option<u32>>>,
}

fn parse_crossref(bytes: &[u8], requested: &str) -> Result<ResearchMetadata> {
    let work: CrossrefResponse = serde_json::from_slice(bytes).context("Read Crossref metadata")?;
    let work = work.message;
    ensure!(
        work.doi.eq_ignore_ascii_case(requested),
        "Crossref returned a different DOI"
    );
    let doi = work.doi.to_ascii_lowercase();
    let title = work
        .title
        .first()
        .map(|title| collapse_whitespace(title))
        .filter(|title| !title.is_empty())
        .unwrap_or_else(|| doi.clone());
    let authors = work
        .author
        .into_iter()
        .filter_map(|author| {
            let name = author.name.unwrap_or_else(|| {
                [author.given, author.family]
                    .into_iter()
                    .flatten()
                    .collect::<Vec<_>>()
                    .join(" ")
            });
            let name = collapse_whitespace(&name);
            (!name.is_empty()).then_some(name)
        })
        .collect();
    let published = work.published.or(work.issued).and_then(|date| {
        let parts = date.date_parts.into_iter().next()?;
        let [Some(year), rest @ ..] = parts.as_slice() else {
            return None;
        };
        let mut date = format!("{year:04}");
        for part in rest.iter().take(2).map_while(|part| *part) {
            date.push_str(&format!("-{part:02}"));
        }
        Some(date)
    });
    let mut source = Url::parse("https://doi.org/")?;
    for segment in doi.split('/') {
        source
            .path_segments_mut()
            .expect("DOI URL is hierarchical")
            .push(segment);
    }
    Ok(ResearchMetadata {
        identifier: format!("doi:{doi}"),
        title,
        authors,
        published,
        source_url: source.into(),
    })
}

fn resolve_arxiv(id: &str) -> Result<ResearchMetadata> {
    let mut url = Url::parse("https://export.arxiv.org/api/query")?;
    url.query_pairs_mut().append_pair("id_list", id);
    let bytes = fetch(&url).context("Resolve arXiv identifier")?;
    parse_arxiv(&bytes, id)
}

#[derive(Deserialize)]
struct ArxivFeed {
    #[serde(default)]
    entry: Vec<ArxivEntry>,
}

#[derive(Deserialize)]
struct ArxivEntry {
    id: String,
    title: String,
    published: Option<String>,
    #[serde(default)]
    author: Vec<ArxivAuthor>,
}

#[derive(Deserialize)]
struct ArxivAuthor {
    name: String,
}

fn parse_arxiv(bytes: &[u8], requested: &str) -> Result<ResearchMetadata> {
    let feed: ArxivFeed = quick_xml::de::from_reader(bytes).context("Read arXiv metadata")?;
    let entry = feed
        .entry
        .into_iter()
        .find(|entry| {
            let Some(id) = arxiv_entry_id(&entry.id) else {
                return false;
            };
            if arxiv_base(requested) == requested {
                arxiv_base(id) == requested
            } else {
                id == requested
            }
        })
        .context("arXiv returned no matching record")?;
    let id = arxiv_entry_id(&entry.id).context("Missing arXiv identifier")?;
    Ok(ResearchMetadata {
        identifier: format!("arxiv:{}", arxiv_base(id)),
        title: collapse_whitespace(&entry.title),
        authors: entry
            .author
            .into_iter()
            .map(|author| collapse_whitespace(&author.name))
            .collect(),
        published: entry.published,
        source_url: format!("https://arxiv.org/abs/{id}"),
    })
}

fn arxiv_entry_id(url: &str) -> Option<&str> {
    let id = url
        .strip_prefix("https://arxiv.org/abs/")
        .or_else(|| url.strip_prefix("http://arxiv.org/abs/"))?;
    valid_arxiv_id(id).then_some(id)
}

fn arxiv_base(id: &str) -> &str {
    id.rsplit_once('v')
        .filter(|(_, suffix)| digits(suffix))
        .map_or(id, |(base, _)| base)
}

fn valid_arxiv_id(id: &str) -> bool {
    if id.len() > 80 {
        return false;
    }
    let base = arxiv_base(id);
    if let Some((archive, number)) = base.split_once('/') {
        return archive.starts_with(|c: char| c.is_ascii_alphabetic())
            && archive
                .bytes()
                .all(|c| c.is_ascii_alphabetic() || matches!(c, b'-' | b'.'))
            && number.len() == 7
            && digits(number);
    }
    base.split_once('.').is_some_and(|(month, number)| {
        month.len() == 4 && digits(month) && matches!(number.len(), 4 | 5) && digits(number)
    })
}

fn digits(value: &str) -> bool {
    !value.is_empty() && value.bytes().all(|byte| byte.is_ascii_digit())
}

fn fetch(url: &Url) -> Result<Vec<u8>> {
    fetch_limited(url, MAX_RESPONSE_BYTES, "*/*")
}

fn fetch_limited(url: &Url, max_bytes: u64, accept: &str) -> Result<Vec<u8>> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .max_redirects(0)
        .build()
        .into();
    let mut response = agent
        .get(url.as_str())
        .header(
            "User-Agent",
            concat!("trusticanum/", env!("CARGO_PKG_VERSION")),
        )
        .header("Accept", accept)
        .call()?;
    ensure!(
        response.status().is_success(),
        "Provider returned {}",
        response.status()
    );
    let mut bytes = Vec::new();
    response
        .body_mut()
        .as_reader()
        .take(max_bytes + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= max_bytes,
        "Provider response exceeds the download limit"
    );
    Ok(bytes)
}

fn collapse_whitespace(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pdf_downloads_use_a_documented_open_access_endpoint() {
        let url = open_pdf_url("doi:10.1371/journal.pone.0170929").unwrap();
        assert_eq!(url.host_str(), Some("journals.plos.org"));
        assert_eq!(url.path(), "/plosone/article/file");
        assert_eq!(
            url.query_pairs().next().unwrap().1,
            "10.1371/journal.pone.0170929"
        );
        assert!(
            open_pdf_url("doi:10.1371/journal.pone.123&redirect=https://example.com").is_none()
        );
        assert!(open_pdf_url("doi:10.1145/3292500.3330701").is_none());
    }

    #[test]
    fn crossref_preserves_author_order_and_partial_date() {
        let data = br#"{"message":{"DOI":"10.1234/Example","title":["Paper"],"author":[{"given":"A","family":"Smith"},{"name":"Standards Group"}],"issued":{"date-parts":[[2025,3]]}}}"#;
        let work = parse_crossref(data, "10.1234/example").unwrap();
        assert_eq!(work.identifier, "doi:10.1234/example");
        assert_eq!(work.authors, ["A Smith", "Standards Group"]);
        assert_eq!(work.published.as_deref(), Some("2025-03"));
        assert!(parse_crossref(data, "10.1234/other").is_err());
    }

    #[test]
    fn arxiv_preserves_version_in_the_source_url() {
        let data = r#"<feed xmlns="http://www.w3.org/2005/Atom"><entry><id>http://arxiv.org/abs/hep-th/9901001v2</id><title>Paper</title><published>1999-01-01</published><author><name>Åuthor</name></author></entry></feed>"#.as_bytes();
        let work = parse_arxiv(data, "hep-th/9901001").unwrap();
        assert_eq!(work.identifier, "arxiv:hep-th/9901001");
        assert_eq!(work.source_url, "https://arxiv.org/abs/hep-th/9901001v2");
        assert!(parse_arxiv(data, "hep-th/9901001v1").is_err());
    }
}
