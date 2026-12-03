//! XMP is rebuilt, not filtered: only gain-map properties a browser uses to
//! render HDR survive. They are Adobe's `hdrgm` and Apple's `HDRGainMap` and
//! `apdi` fields, each value a number, a boolean or Apple's gain-map URN.
//! They are re-emitted on one `rdf:Description`, which is where browsers look
//! for them. Text, people, places, dates and every other namespace are absent
//! by construction. XMP that does not parse keeps nothing.
use std::fmt::Write as _;

use quick_xml::NsReader;
use quick_xml::events::{BytesStart, Event};
use quick_xml::name::{Namespace, ResolveResult};

const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
const HDRGM: &str = "http://ns.adobe.com/hdr-gain-map/1.0/";
const HDR_GAIN_MAP: &str = "http://ns.apple.com/HDRGainMap/1.0/";
const APDI: &str = "http://ns.apple.com/pixeldatainfo/1.0/";
const APPLE_GAIN_MAP: &str = "urn:com:apple:photo:2020:aux:hdrgainmap";

/// Kept properties as (namespace, prefix, name), in output order.
const FIELDS: [(&str, &str, &str); 14] = [
    (HDRGM, "hdrgm", "Version"),
    (HDRGM, "hdrgm", "BaseRenditionIsHDR"),
    (HDRGM, "hdrgm", "GainMapMin"),
    (HDRGM, "hdrgm", "GainMapMax"),
    (HDRGM, "hdrgm", "Gamma"),
    (HDRGM, "hdrgm", "OffsetSDR"),
    (HDRGM, "hdrgm", "OffsetHDR"),
    (HDRGM, "hdrgm", "HDRCapacityMin"),
    (HDRGM, "hdrgm", "HDRCapacityMax"),
    (HDR_GAIN_MAP, "HDRGainMap", "HDRGainMapVersion"),
    (HDR_GAIN_MAP, "HDRGainMap", "HDRGainMapHeadroom"),
    (APDI, "apdi", "AuxiliaryImageType"),
    (APDI, "apdi", "NativeFormat"),
    (APDI, "apdi", "StoredFormat"),
];
const VERSION: usize = 0;
const AUXILIARY_TYPE: usize = 11;
/// Per-channel values are at most red, green and blue.
const CHANNELS: usize = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
enum Value {
    One(String),
    Seq(Vec<String>),
}

/// The kept gain-map properties of one XMP packet, indexed by `FIELDS`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Properties([Option<Value>; FIELDS.len()]);

/// An element whose text is being collected as one property's value.
struct Capture {
    field: usize,
    depth: usize,
    texts: Vec<String>,
    seq: bool,
}

pub(super) fn gain_map_properties(packet: &[u8]) -> Properties {
    read(packet).unwrap_or_default()
}

fn read(packet: &[u8]) -> Option<Properties> {
    let mut reader = NsReader::from_reader(packet);
    let mut properties = Properties::default();
    // Depths of open `rdf:Description` elements, and the element being captured.
    let mut descriptions = Vec::new();
    let mut capture: Option<Capture> = None;
    let mut depth = 0;
    loop {
        let (namespace, event) = reader.read_resolved_event().ok()?;
        let element = bound(&namespace);
        match event {
            Event::Start(start) => {
                depth += 1;
                if let Some(open) = capture.as_mut() {
                    open.seq |= element == Some(RDF) && start.local_name().as_ref() == "Seq";
                } else if element == Some(RDF) && start.local_name().as_ref() == "Description" {
                    properties.attributes(&reader, &start);
                    descriptions.push(depth);
                } else if descriptions.last() == Some(&(depth - 1)) {
                    capture = field(element, start.local_name().as_ref()).map(|field| Capture {
                        field,
                        depth,
                        texts: Vec::new(),
                        seq: false,
                    });
                }
            }
            Event::Empty(start) => {
                if capture.is_none()
                    && element == Some(RDF)
                    && start.local_name().as_ref() == "Description"
                {
                    properties.attributes(&reader, &start);
                }
            }
            Event::Text(text) => {
                if let Some(open) = capture.as_mut() {
                    let text = text.trim();
                    if !text.is_empty() {
                        open.texts.push(text.to_owned());
                    }
                }
            }
            Event::End(_) => {
                if capture.as_ref().is_some_and(|open| open.depth == depth) {
                    if let Some(open) = capture.take() {
                        properties.insert(open.field, open.value());
                    }
                } else if descriptions.last() == Some(&depth) {
                    descriptions.pop();
                }
                depth = depth.checked_sub(1)?;
            }
            Event::Eof => return Some(properties),
            _ => {}
        }
    }
}

fn bound<'a>(namespace: &ResolveResult<'a>) -> Option<&'a str> {
    match namespace {
        ResolveResult::Bound(Namespace(uri)) => Some(uri),
        _ => None,
    }
}

fn field(namespace: Option<&str>, name: &str) -> Option<usize> {
    let namespace = namespace?;
    FIELDS
        .iter()
        .position(|(uri, _, local)| *uri == namespace && *local == name)
}

/// A value a browser can use: a decimal number, a boolean or Apple's gain-map
/// URN. Anything else could carry text, so it is not kept.
fn usable(value: &str) -> bool {
    let number = value.strip_prefix('-').unwrap_or(value);
    let (mantissa, exponent) = number
        .split_once(['e', 'E'])
        .map_or((number, None), |(mantissa, exponent)| {
            (mantissa, Some(exponent))
        });
    let (whole, fraction) = mantissa.split_once('.').unwrap_or((mantissa, "0"));
    let digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    let numeric = digits(whole)
        && digits(fraction)
        && exponent
            .is_none_or(|exponent| digits(exponent.strip_prefix(['-', '+']).unwrap_or(exponent)));
    (value.len() <= 32 && numeric) || matches!(value, "True" | "False" | APPLE_GAIN_MAP)
}

impl Capture {
    fn value(self) -> Option<Value> {
        match (self.seq, self.texts.as_slice()) {
            (false, [one]) => Some(Value::One(one.clone())),
            (true, texts) if (1..=CHANNELS).contains(&texts.len()) => Some(Value::Seq(self.texts)),
            _ => None,
        }
    }
}

impl Properties {
    fn attributes(&mut self, reader: &NsReader<&[u8]>, start: &BytesStart<'_>) {
        for attribute in start.attributes().flatten() {
            let (namespace, name) = reader.resolver().resolve_attribute(attribute.key);
            if let Some(field) = field(bound(&namespace), name.as_ref()) {
                self.insert(field, Some(Value::One(attribute.value.trim().to_owned())));
            }
        }
    }

    /// Keeps the first usable value seen for each field.
    fn insert(&mut self, field: usize, value: Option<Value>) {
        let usable = value.filter(|value| match value {
            Value::One(one) => usable(one),
            Value::Seq(seq) => seq.iter().all(|one| usable(one)),
        });
        if let Some(slot) = self.0.get_mut(field).filter(|slot| slot.is_none()) {
            *slot = usable;
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.iter().all(Option::is_none)
    }

    /// Adobe/Ultra HDR signalling: `hdrgm:Version` is present.
    pub(super) fn adobe(&self) -> bool {
        self.0[VERSION].is_some()
    }

    /// The image this XMP describes is itself a gain map.
    pub(super) fn marks_gain_map(&self) -> bool {
        self.adobe() || self.0[AUXILIARY_TYPE] == Some(Value::One(APPLE_GAIN_MAP.to_owned()))
    }

    /// One canonical packet. `gain_map_length` adds the `GContainer`
    /// directory a primary image uses to point at its gain map.
    pub(super) fn write(&self, gain_map_length: Option<usize>) -> Vec<u8> {
        let mut declarations = String::new();
        let mut attributes = String::new();
        let mut elements = String::new();
        let mut declared: Vec<&str> = Vec::new();
        for ((uri, prefix, name), value) in FIELDS.iter().zip(&self.0) {
            let Some(value) = value else { continue };
            if !declared.contains(prefix) {
                declared.push(prefix);
                let _ = write!(declarations, " xmlns:{prefix}=\"{uri}\"");
            }
            match value {
                Value::One(one) => {
                    let _ = write!(attributes, " {prefix}:{name}=\"{one}\"");
                }
                Value::Seq(seq) => {
                    let _ = write!(elements, "<{prefix}:{name}><rdf:Seq>");
                    for one in seq {
                        let _ = write!(elements, "<rdf:li>{one}</rdf:li>");
                    }
                    let _ = write!(elements, "</rdf:Seq></{prefix}:{name}>");
                }
            }
        }
        if let Some(length) = gain_map_length {
            declarations.push_str(
                " xmlns:Container=\"http://ns.google.com/photos/1.0/container/\" \
                 xmlns:Item=\"http://ns.google.com/photos/1.0/container/item/\"",
            );
            let _ = write!(
                elements,
                "<Container:Directory><rdf:Seq>\
                 <rdf:li rdf:parseType=\"Resource\"><Container:Item Item:Semantic=\"Primary\" Item:Mime=\"image/jpeg\"/></rdf:li>\
                 <rdf:li rdf:parseType=\"Resource\"><Container:Item Item:Semantic=\"GainMap\" Item:Mime=\"image/jpeg\" Item:Length=\"{length}\"/></rdf:li>\
                 </rdf:Seq></Container:Directory>"
            );
        }
        format!(
            "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\"><rdf:RDF xmlns:rdf=\"{RDF}\">\
             <rdf:Description rdf:about=\"\"{declarations}{attributes}>{elements}</rdf:Description>\
             </rdf:RDF></x:xmpmeta>"
        )
        .into_bytes()
    }
}

#[cfg(test)]
mod tests {
    use super::{Properties, gain_map_properties};

    const RDF: &str = r#"xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#""#;

    fn packet(description: &str) -> Vec<u8> {
        format!(r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF {RDF}>{description}</rdf:RDF></x:xmpmeta>"#)
            .into_bytes()
    }

    #[test]
    fn keeps_gain_map_fields_in_any_form_and_drops_everything_else() {
        let input = packet(
            r#"<rdf:Description xmlns:g="http://ns.adobe.com/hdr-gain-map/1.0/"
                 xmlns:dc="http://purl.org/dc/elements/1.1/" g:Version="1.0" dc:format="secret">
               <g:GainMapMax><rdf:Seq><rdf:li>2.5</rdf:li><rdf:li>2</rdf:li><rdf:li>1e1</rdf:li></rdf:Seq></g:GainMapMax>
               <g:HDRCapacityMax> 2.5 </g:HDRCapacityMax>
               <g:Gamma>secret</g:Gamma>
               <dc:creator><rdf:Seq><rdf:li>secret</rdf:li></rdf:Seq></dc:creator>
             </rdf:Description>
             <rdf:Description xmlns:a="http://ns.apple.com/pixeldatainfo/1.0/">
               <a:AuxiliaryImageType>urn:com:apple:photo:2020:aux:hdrgainmap</a:AuxiliaryImageType>
             </rdf:Description>"#,
        );
        let properties = gain_map_properties(&input);
        assert!(properties.adobe() && properties.marks_gain_map());
        let written = properties.write(None);
        let text = String::from_utf8(written.clone()).unwrap();
        assert!(!text.contains("secret") && !text.contains("dc:"));
        assert!(text.contains(r#" hdrgm:Version="1.0""#));
        assert!(text.contains(r#" hdrgm:HDRCapacityMax="2.5""#));
        assert!(text.contains("<hdrgm:GainMapMax><rdf:Seq><rdf:li>2.5</rdf:li><rdf:li>2</rdf:li><rdf:li>1e1</rdf:li></rdf:Seq></hdrgm:GainMapMax>"));
        assert!(
            text.contains(r#" apdi:AuxiliaryImageType="urn:com:apple:photo:2020:aux:hdrgainmap""#)
        );
        assert_eq!(gain_map_properties(&written), properties);
    }

    #[test]
    fn apple_gain_maps_are_recognised_without_adobe_fields() {
        let apple = gain_map_properties(&packet(
            r#"<rdf:Description xmlns:apdi="http://ns.apple.com/pixeldatainfo/1.0/"
                 xmlns:HDRGainMap="http://ns.apple.com/HDRGainMap/1.0/"
                 apdi:AuxiliaryImageType="urn:com:apple:photo:2020:aux:hdrgainmap"
                 HDRGainMap:HDRGainMapVersion="65536"/>"#,
        ));
        assert!(apple.marks_gain_map() && !apple.adobe());
        let version_only = gain_map_properties(&packet(
            r#"<rdf:Description xmlns:HDRGainMap="http://ns.apple.com/HDRGainMap/1.0/"
                 HDRGainMap:HDRGainMapVersion="65536"/>"#,
        ));
        assert!(!version_only.is_empty() && !version_only.marks_gain_map());
    }

    #[test]
    fn a_primary_points_at_its_gain_map() {
        let properties = gain_map_properties(&packet(
            r#"<rdf:Description xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/" hdrgm:Version="1.0"/>"#,
        ));
        let text = String::from_utf8(properties.write(Some(1234))).unwrap();
        assert!(
            text.contains(r#"Item:Semantic="GainMap" Item:Mime="image/jpeg" Item:Length="1234""#)
        );
        assert!(text.contains(r#"container/" xmlns:Item="#));
        assert_eq!(gain_map_properties(text.as_bytes()), properties);
    }

    #[test]
    fn unusable_or_unparsable_xmp_keeps_nothing() {
        for input in [
            packet(
                r#"<rdf:Description xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/" hdrgm:Version="1.0 &amp; more"/>"#,
            ),
            packet(
                r#"<rdf:Description xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/"><hdrgm:Gamma><rdf:Seq><rdf:li>1</rdf:li><rdf:li>1</rdf:li><rdf:li>1</rdf:li><rdf:li>1</rdf:li></rdf:Seq></hdrgm:Gamma></rdf:Description>"#,
            ),
            packet(
                r#"<rdf:Description xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/" hdrgm:Gamma="-.5" hdrgm:GainMapMin="1e" hdrgm:GainMapMax="123456789012345678901234567890123"/>"#,
            ),
            packet(
                r#"<hdrgm:Version xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/">1.0</hdrgm:Version>"#,
            ),
            b"<x:xmpmeta><unclosed>".to_vec(),
            b"</x:xmpmeta>".to_vec(),
        ] {
            assert_eq!(
                gain_map_properties(&input),
                Properties::default(),
                "{}",
                String::from_utf8_lossy(&input)
            );
        }
    }

    #[test]
    fn the_first_usable_value_wins() {
        let properties = gain_map_properties(&packet(
            r#"<rdf:Description xmlns:hdrgm="http://ns.adobe.com/hdr-gain-map/1.0/" hdrgm:Gamma="x">
                 <hdrgm:Gamma>1</hdrgm:Gamma><hdrgm:Gamma>2</hdrgm:Gamma>
               </rdf:Description>"#,
        ));
        let text = String::from_utf8(properties.write(None)).unwrap();
        assert!(text.contains(r#"hdrgm:Gamma="1""#) && !text.contains(r#""2""#));
    }
}
