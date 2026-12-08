//! Slack's emoji by the names Slack gives them: the standard ones from
//! the table in `third-party/emoji-data` (its README says where it comes
//! from), and a workspace's custom ones as the images its download holds
//! (`custom_emoji`, `custom_emoji_images`). A name in neither, or whose
//! image is not held, stays `:name:`.

use std::collections::{BTreeMap, HashMap};
use std::sync::LazyLock;

use datalib_etl::blob_cas::CasEdgeRow;
use datalib_etl_render::html::emoji_image;
use datalib_etl_render::inputs::Lookup;
use datalib_etl_slack::ingest::schema_raw::{
    CustomEmojiImageRow, CUSTOM_EMOJI, CUSTOM_EMOJI_IMAGES,
};
use regex::{Captures, Regex};

static TABLE: LazyLock<HashMap<&'static str, String>> = LazyLock::new(|| {
    include_str!(env!("SLACK_SHORTCODES_TSV"))
        .lines()
        .filter_map(|line| {
            let (name, codepoints) = line.split_once('\t')?;
            Some((name, decode(codepoints)?))
        })
        .collect()
});

fn decode(codepoints: &str) -> Option<String> {
    codepoints
        .split('-')
        .map(|hex| char::from_u32(u32::from_str_radix(hex, 16).ok()?))
        .collect()
}

/// The emoji a shortcode names, without its colons: `thinking_face`, or
/// a skin tone as Slack appends it to a reaction's name,
/// `+1::skin-tone-2`. An emoji with no such tone shows untoned, followed
/// by the tone's swatch, which is what those codepoints are.
pub fn lookup(name: &str) -> Option<String> {
    if let Some(e) = TABLE.get(name) {
        return Some(e.clone());
    }
    let (base, tone) = name.split_once("::")?;
    Some(format!("{}{}", TABLE.get(base)?, TABLE.get(tone)?))
}

// A tone follows its emoji as a second shortcode, `:+1::skin-tone-2:`.
static SHORTCODE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r":([a-z0-9_+\-]+(?:::skin-tone-[2-6](?:-[2-6])?)?):").unwrap());

/// Every `:shortcode:` in `text` Slack would draw as a standard emoji,
/// as that emoji; anything else as written.
pub fn emojize(text: &str) -> String {
    SHORTCODE
        .replace_all(text, |caps: &Captures<'_>| {
            lookup(&caps[1]).unwrap_or_else(|| caps[0].to_string())
        })
        .into_owned()
}

/// What `emoji.list` says a custom emoji is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Listed {
    /// An image, fetched from this address.
    Image(String),
    /// Another name, custom or standard.
    Alias(String),
}

/// A workspace's custom emoji as one thread reads them. Both are
/// recording lookups, so a thread that names an emoji renders again
/// when it is listed or its image arrives.
#[derive(Clone, Copy)]
pub struct CustomEmoji<'a> {
    /// `custom_emoji`, by name.
    pub listed: Lookup<'a, BTreeMap<String, Listed>>,
    /// The `custom_emoji_images` edges whose image is held, by edge id.
    pub held: Lookup<'a, BTreeMap<String, String>>,
    /// The step whose blob store holds the images.
    pub blob_step: &'a str,
}

impl CustomEmoji<'_> {
    pub fn new<'a>(
        inputs: &'a datalib_etl_render::inputs::Inputs,
        listed: &'a BTreeMap<String, Listed>,
        held: &'a BTreeMap<String, String>,
        blob_step: &'a str,
    ) -> CustomEmoji<'a> {
        CustomEmoji {
            listed: inputs.lookup(CUSTOM_EMOJI, listed),
            held: inputs.lookup(CUSTOM_EMOJI_IMAGES, held),
            blob_step,
        }
    }

    /// The address of the image `name` shows, when the workspace lists it
    /// and its image is held. An alias is followed once.
    pub fn image(&self, name: &str) -> Option<String> {
        match self.listed.get(name)? {
            Listed::Image(url) => self.held_image(name, url),
            Listed::Alias(target) => match self.listed.get(target)? {
                Listed::Image(url) => self.held_image(target, url),
                Listed::Alias(_) => None,
            },
        }
    }

    fn held_image(&self, name: &str, url: &str) -> Option<String> {
        self.held
            .get(&CustomEmojiImageRow::pk_recipe(name, url))
            .map(|_| datalib_blob_store::ref_address(self.blob_step, CUSTOM_EMOJI_IMAGES, url))
    }

    /// The standard emoji a custom alias names, as [`lookup`] gives it.
    fn aliased_standard(&self, name: &str) -> Option<String> {
        let (base, tone) = match name.split_once("::") {
            Some((base, tone)) => (base, Some(tone)),
            None => (name, None),
        };
        let Listed::Alias(target) = self.listed.get(base)? else {
            return None;
        };
        lookup(&match tone {
            Some(tone) => format!("{target}::{tone}"),
            None => target.clone(),
        })
    }
}

/// How one shortcode is drawn.
enum Drawn {
    /// Text: a standard emoji, or the shortcode as written.
    Text(String),
    /// A custom emoji's `<img>`, then any skin tone's swatch.
    Image(String),
}

fn draw(name: &str, written: &str, custom: Option<CustomEmoji<'_>>) -> Drawn {
    if let Some(e) = lookup(name) {
        return Drawn::Text(e);
    }
    let Some(custom) = custom else {
        return Drawn::Text(written.to_string());
    };
    if let Some(e) = custom.aliased_standard(name) {
        return Drawn::Text(e);
    }
    let (base, tone) = match name.split_once("::") {
        Some((base, tone)) => (base, TABLE.get(tone).map(String::as_str)),
        None => (name, None),
    };
    match custom.image(base) {
        Some(address) => Drawn::Image(format!(
            "{}{}",
            emoji_image(&address, &format!(":{base}:")),
            tone.unwrap_or_default()
        )),
        None => Drawn::Text(written.to_string()),
    }
}

/// [`emojize`], and with `custom` each of the workspace's emoji whose
/// image is held as that image. `escape` is applied to the text around
/// and in place of each emoji, never to an image.
pub fn emojize_with(
    text: &str,
    custom: Option<CustomEmoji<'_>>,
    escape: impl Fn(&str) -> String,
) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending = String::new();
    let mut last = 0;
    for caps in SHORTCODE.captures_iter(text) {
        let whole = caps.get(0).expect("a match has a whole");
        pending.push_str(&text[last..whole.start()]);
        match draw(&caps[1], whole.as_str(), custom) {
            Drawn::Text(t) => pending.push_str(&t),
            Drawn::Image(img) => {
                out.push_str(&escape(&std::mem::take(&mut pending)));
                out.push_str(&img);
            }
        }
        last = whole.end();
    }
    pending.push_str(&text[last..]);
    out.push_str(&escape(&pending));
    out
}

/// A reaction's emoji: what it shows as text, and the address of its
/// image when it is one of the workspace's own and held.
pub fn reaction(name: &str, custom: Option<CustomEmoji<'_>>) -> (String, Option<String>) {
    let written = format!(":{name}:");
    match draw(name, &written, custom) {
        Drawn::Text(t) => (t, None),
        Drawn::Image(_) => {
            let base = name.split_once("::").map_or(name, |(base, _)| base);
            let image = custom.and_then(|c| c.image(base));
            (format!(":{base}:"), image)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use datalib_etl_render::inputs::Inputs;

    /// The regression: these are Slack's names, and GitHub's table
    /// (the `emojis` crate we used) knows none of them.
    #[test]
    fn slack_names_that_github_does_not_use() {
        assert_eq!(emojize(":thinking_face:"), "🤔");
        assert_eq!(emojize(":rolling_on_the_floor_laughing:"), "🤣");
        assert_eq!(emojize(":star-struck:"), "🤩");
        assert_eq!(emojize(":flag-ca:"), "🇨🇦");
        assert_eq!(emojize(":woman-facepalming:"), "🤦\u{200d}♀\u{fe0f}");
        assert_eq!(emojize(":+1: :thumbsup: :tada:"), "👍 👍 🎉");
    }

    /// The regression: a toned emoji showed as `👍:skin-tone-2:`.
    #[test]
    fn a_skin_tone_joins_its_emoji() {
        assert_eq!(emojize(":+1::skin-tone-2:"), "👍🏻");
        assert_eq!(lookup("+1::skin-tone-6").as_deref(), Some("👍🏿"));
        assert_eq!(
            emojize(":woman-facepalming::skin-tone-4:"),
            "🤦🏽\u{200d}♀\u{fe0f}"
        );
        assert_eq!(
            lookup("handshake::skin-tone-2-3").as_deref(),
            Some("🫱🏻\u{200d}🫲🏼")
        );
        // An emoji that takes no tone keeps the swatch Slack drew.
        assert_eq!(emojize(":tada::skin-tone-3:"), "🎉🏼");
        assert_eq!(emojize(":skin-tone-3:"), "🏼");
    }

    #[test]
    fn a_name_slack_does_not_know_is_left_as_written() {
        for text in [
            ":notarealemoji:",
            ":my-team-parrot:",
            ":my-team-parrot::skin-tone-2:",
            ":Thinking_Face:",
            "at 10:30:00",
        ] {
            assert_eq!(emojize(text), text);
        }
        assert_eq!(lookup("my-team-parrot::skin-tone-2"), None);
    }

    const DANCE: &str = "https://emoji.example.com/ferengi-dance.gif";

    /// The workspace's emoji: one held, one whose image is not, one
    /// alias to each kind.
    fn workspace() -> (BTreeMap<String, Listed>, BTreeMap<String, String>) {
        let listed = [
            ("ferengi-dance", Listed::Image(DANCE.into())),
            (
                "tribble",
                Listed::Image("https://emoji.example.com/tribble.png".into()),
            ),
            ("latinum", Listed::Alias("ferengi-dance".into())),
            ("qapla", Listed::Alias("muscle".into())),
        ]
        .map(|(n, l)| (n.to_string(), l))
        .into();
        let held = [(
            CustomEmojiImageRow::pk_recipe("ferengi-dance", DANCE),
            "ab".repeat(32),
        )]
        .into();
        (listed, held)
    }

    /// The held image, labelled with the name a message wrote.
    fn dance_img(written: &str) -> String {
        format!(
            "<img class=\"emoji\" src=\"/data/slack/ingest/ref/custom_emoji_images/{}\" \
             alt=\":{written}:\" title=\":{written}:\">",
            urlencoding::encode(DANCE)
        )
    }

    /// The regression (#2317): a workspace's own emoji showed as its
    /// `:name:` where Slack shows its image.
    #[test]
    fn a_held_custom_emoji_is_its_image_and_one_not_held_its_name() {
        let (listed, held) = workspace();
        let inputs = Inputs::default();
        let custom = CustomEmoji::new(&inputs, &listed, &held, "slack/ingest");
        let drawn = emojize_with(
            ":ferengi-dance: :latinum: :tribble: :qapla: :nog: :+1:",
            Some(custom),
            str::to_string,
        );
        let (dance, latinum) = (dance_img("ferengi-dance"), dance_img("latinum"));
        assert_eq!(drawn, format!("{dance} {latinum} :tribble: 💪 :nog: 👍"));
        let declared: Vec<(String, String)> = inputs
            .declared()
            .into_iter()
            .map(|i| (i.table, i.id))
            .collect();
        for want in [
            (CUSTOM_EMOJI, "ferengi-dance".to_string()),
            (CUSTOM_EMOJI, "nog".to_string()),
            (
                CUSTOM_EMOJI_IMAGES,
                CustomEmojiImageRow::pk_recipe("ferengi-dance", DANCE),
            ),
        ] {
            let want = (want.0.to_string(), want.1);
            assert!(declared.contains(&want), "{want:?} not declared");
        }
    }

    /// Plain text is escaped around an image, never inside it, and a
    /// tone after a custom emoji keeps its swatch.
    #[test]
    fn escaping_skips_the_image() {
        let (listed, held) = workspace();
        let inputs = Inputs::default();
        let custom = Some(CustomEmoji::new(&inputs, &listed, &held, "slack/ingest"));
        let drawn = emojize_with("*a* :ferengi-dance::skin-tone-2: _b_", custom, |s| {
            s.replace('*', "\\*").replace('_', "\\_")
        });
        assert_eq!(
            drawn,
            format!("\\*a\\* {}🏻 \\_b\\_", dance_img("ferengi-dance"))
        );
    }

    #[test]
    fn a_reaction_names_its_image() {
        let (listed, held) = workspace();
        let inputs = Inputs::default();
        let custom = Some(CustomEmoji::new(&inputs, &listed, &held, "slack/ingest"));
        let address = format!(
            "/data/slack/ingest/ref/custom_emoji_images/{}",
            urlencoding::encode(DANCE)
        );
        assert_eq!(
            reaction("latinum", custom),
            (":latinum:".to_string(), Some(address))
        );
        assert_eq!(reaction("tribble", custom), (":tribble:".to_string(), None));
        assert_eq!(reaction("qapla", custom), ("💪".to_string(), None));
        assert_eq!(reaction("tada", None), ("🎉".to_string(), None));
    }

    #[test]
    fn the_table_is_whole() {
        assert!(TABLE.len() > 3900, "{} shortcodes", TABLE.len());
        let lines = include_str!(env!("SLACK_SHORTCODES_TSV")).lines().count();
        assert_eq!(TABLE.len(), lines, "a line the table could not read");
    }
}
