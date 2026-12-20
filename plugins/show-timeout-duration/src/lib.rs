use std::{
   cell::RefCell,
   collections::{
      HashMap,
      HashSet,
   },
};

use sunbird::plugin::{
   gateway::{
      Filter,
      Payload,
      Subscription,
      subscribe,
   },
   host::{
      defer,
      now,
      running_on,
      sleep,
   },
   json::Value,
   stores::{
      Cell,
      find_message,
      sql,
   },
   types::Platform,
   ui::{
      Decorator,
      Glyph,
      GlyphArt,
      Piece,
      Rendered,
      current_place,
      decorate,
   },
};
use sunbird_sdk::{
   Decoration,
   Event,
};

const RED: u32 = 0xFFED4245;
const CLOCK: &str = r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path fill-rule="evenodd" d="M12 2a10 10 0 1 0 0 20a10 10 0 1 0 0-20zm-1 5h2v5.4l3.6 2.1l-1 1.7L11 13.6z"/></svg>"#;
const CLOCK_PNG: &str =
   "res://design_components_icon_native_redesign_generated_images_clockwarningicon";

#[derive(Clone, Copy, sunbird_sdk::Choice)]
enum Style {
   #[choice(value = "tooltip", label = "In the timeout icon's tooltip")]
   Tooltip,
   #[choice(value = "inline", label = "Next to the name")]
   Inline,
}

#[derive(sunbird_sdk::Settings)]
struct Options {
   #[setting(
      key = "displayStyle",
      title = "Show the time left",
      description = "Phones always show it next to the name",
      default = Style::Tooltip
   )]
   style: Style,
}

#[derive(Clone, Copy, sunbird_sdk::Tag)]
enum Hook {
   Tooltip,
   Header,
   Tick,
   MessageCreate,
   MessageUpdate,
   MemberUpdate,
}

#[derive(sunbird_sdk::FromJson)]
struct User {
   id:       Option<u64>,
   username: Option<String>,
}

/// What a member object says of their timeout.
enum Timeout {
   /// Nothing, as in an update of another field.
   Unsaid,
   Over,
   /// In Unix ms.
   Until(u64),
}

impl FromJson for Timeout {
   fn from_json(value: Value) -> Option<Self> {
      Some(
         value
            .text()
            .as_deref()
            .and_then(unix_ms)
            .map_or(Self::Over, Self::Until),
      )
   }

   fn from_field(field: Option<Value>) -> Option<Self> {
      field.map_or(Some(Self::Unsaid), Self::from_json)
   }
}

#[derive(sunbird_sdk::FromJson)]
struct Member {
   user:                         Option<User>,
   user_id:                      Option<u64>,
   guild_id:                     Option<u64>,
   communication_disabled_until: Timeout,
}

#[derive(sunbird_sdk::FromJson)]
struct Message {
   author:     Option<User>,
   channel_id: Option<u64>,
   guild_id:   Option<u64>,
   member:     Option<Member>,
}

#[derive(Clone)]
struct Author {
   user:    u64,
   name:    Option<String>,
   channel: Option<u64>,
   guild:   Option<u64>,
}

#[derive(Default)]
struct State {
   authors: HashMap<u64, Author>,
   /// When each `(guild, user)` timeout ends, in Unix ms.
   ends:    HashMap<(u64, u64), u64>,
   /// Messages whose cache rows were read already.
   read:    HashSet<u64>,
   /// Messages showing a time left, which count down every second.
   counted: HashSet<u64>,
   /// Whether [`count_down`] runs.
   ticking: bool,
   /// The `(guild, user)` whose timeout the gateway told of, which the cache
   /// can be behind on.
   told:    HashSet<(u64, u64)>,
}

thread_local! {
   static STATE: RefCell<State> = RefCell::new(State::default());
   static DECORATOR: RefCell<Option<Decorator>> = const { RefCell::new(None) };
   static SUBSCRIPTIONS: RefCell<Vec<Subscription>> = const { RefCell::new(Vec::new()) };
}

/// `2026-11-30T10:00:00.000000+00:00` as Unix ms. Discord sends UTC.
fn unix_ms(stamp: &str) -> Option<u64> {
   let number = |range: std::ops::Range<usize>| stamp.get(range)?.parse::<u64>().ok();
   let (year, month, day) = (number(0..4)?, number(5..7)?, number(8..10)?);
   let (hour, minute, second) = (number(11..13)?, number(14..16)?, number(17..19)?);
   let year = if month <= 2 { year - 1 } else { year };
   let era = year / 400;
   let of_era = year % 400;
   let shifted = if month > 2 { month - 3 } else { month + 9 };
   let of_year = (153 * shifted + 2) / 5 + day - 1;
   let days = era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468;
   Some(((days * 24 + hour) * 60 + minute) * 60_000 + second * 1000)
}

fn remember_member(
   state: &mut State,
   member: &Member,
   guild: Option<u64>,
   user: Option<u64>,
   from_gateway: bool,
) {
   let end = match member.communication_disabled_until {
      Timeout::Unsaid => return,
      Timeout::Over => None,
      Timeout::Until(end) => Some(end),
   };
   let Some(user) = user
      .or(member.user_id)
      .or_else(|| member.user.as_ref().and_then(|user| user.id))
   else {
      return;
   };
   let Some(guild) = guild.or(member.guild_id) else {
      return;
   };
   let key = (guild, user);
   if from_gateway {
      state.told.insert(key);
   } else if state.told.contains(&key) {
      return;
   }
   match end {
      Some(end) if end > now() => state.ends.insert(key, end),
      _ => state.ends.remove(&key),
   };
}

fn remember_message(id: u64, message: &Message, from_gateway: bool) {
   let Some(author) = &message.author else {
      return;
   };
   let Some(user) = author.id else {
      return;
   };
   STATE.with_borrow_mut(|state| {
      let prev = state.authors.get(&id);
      let channel = message.channel_id.or_else(|| prev.and_then(|a| a.channel));
      let guild = message.guild_id.or_else(|| prev.and_then(|a| a.guild));
      let name = author
         .username
         .clone()
         .or_else(|| prev.and_then(|a| a.name.clone()));
      state.authors.insert(id, Author {
         user,
         name,
         channel,
         guild,
      });
      if let Some(member) = &message.member {
         remember_member(state, member, guild, Some(user), from_gateway);
      }
   });
}

fn left(ms: u64) -> String {
   let total = ms.div_ceil(1000);
   let parts = [
      (total / 86_400, 'd'),
      (total % 86_400 / 3600, 'h'),
      (total % 3600 / 60, 'm'),
      (total % 60, 's'),
   ];
   parts
      .iter()
      .filter(|(value, _)| *value > 0)
      .map(|(value, unit)| format!("{value}{unit}"))
      .collect::<Vec<_>>()
      .join(" ")
}

async fn first_text(query: &str, key: String) -> Option<String> {
   let rows = sql(query.to_owned(), vec![key]).await.ok()?;
   match rows.rows.into_iter().next()?.into_iter().next()? {
      Cell::Text(text) => Some(text),
      Cell::Blob(bytes) => String::from_utf8(bytes).ok(),
      _ => None,
   }
}

/// The server `channel` is in, which messages loaded from a channel's history
/// do not name. The client can draw one before it caches the channel, so one
/// that is missing is asked for a few times.
async fn guild_of(channel: u64) -> Option<u64> {
   let query = "SELECT COALESCE(json_extract(CAST(v AS TEXT), '$.guild_id'), '') FROM channels \
                WHERE substr(k, -20) = ? LIMIT 1";
   for _ in 0..5 {
      if let Some(guild) = first_text(query, format!("{channel:020}")).await {
         return guild.parse().ok();
      }
      sleep(1000).await;
   }
   None
}

/// Reads message `id` and its author's member row from the client's cache.
/// Member keys are `guild:user`, both zero-padded to 20 digits. Whether the
/// message is worth drawing again.
async fn read_cache(id: u64) -> bool {
   if !STATE.with_borrow(|state| state.authors.contains_key(&id))
      && let Some(message) = find_message(id).await
      && let Some(message) = Message::from_json(message.json())
   {
      remember_message(id, &message, false);
   }
   let Some(author) = STATE.with_borrow(|state| state.authors.get(&id).cloned()) else {
      return false;
   };
   let guild = match (author.guild, author.channel) {
      (None, Some(channel)) => guild_of(channel).await,
      (guild, _) => guild,
   };
   let (Some(guild), user) = (guild, author.user) else {
      return false;
   };
   STATE.with_borrow_mut(|state| {
      if let Some(author) = state.authors.get_mut(&id) {
         author.guild = Some(guild);
      }
   });
   if STATE.with_borrow(|state| state.ends.contains_key(&(guild, user))) {
      return true;
   }
   let query = "SELECT CAST(v AS TEXT) FROM members WHERE k = ? LIMIT 1";
   if let Some(text) = first_text(query, format!("{guild:020}:{user:020}")).await
      && let Some(member) = Member::parse(&text)
   {
      STATE.with_borrow_mut(|state| {
         remember_member(state, &member, Some(guild), Some(user), false);
      });
   }
   true
}

fn redraw(id: Option<u64>) {
   DECORATOR.with_borrow(|decorator| {
      if let Some(decorator) = decorator {
         decorator.invalidate(id);
      }
   });
}

/// Draws in the icon's tooltip, or next to the name when asked to and where
/// the client's icon can't be reached, as on phones.
fn place(style: Style) -> Result<(), String> {
   let draw = |hook: Hook, place: Decoration| decorate(hook.into(), place.name(), 0);
   let decorator = match style {
      Style::Tooltip => {
         draw(Hook::Tooltip, Decoration::TimeoutTooltip)
            .or_else(|_| draw(Hook::Header, Decoration::MessageHeader))
      },
      Style::Inline => draw(Hook::Header, Decoration::MessageHeader),
   };
   DECORATOR.set(Some(decorator.map_err(|err| err.name().to_owned())?));
   Ok(())
}

/// Redraws the time left in the open channel every second while any is shown,
/// and once anywhere when it runs out.
async fn count_down() {
   loop {
      sleep(1000).await;
      let channel = current_place().channel;
      let (due, ticking) = STATE.with_borrow_mut(|state| {
         let State {
            authors,
            ends,
            counted,
            ..
         } = state;
         let at = now();
         let mut due = Vec::new();
         counted.retain(|id| {
            let Some(author) = authors.get(id) else {
               return false;
            };
            let end = author
               .guild
               .and_then(|guild| ends.get(&(guild, author.user)));
            let running = end.is_some_and(|end| *end > at);
            if author.channel == channel || !running {
               due.push(*id);
            }
            running
         });
         state.ticking = !counted.is_empty();
         (due, state.ticking)
      });
      for id in due {
         redraw(Some(id));
      }
      if !ticking {
         return;
      }
   }
}

struct ShowTimeoutDuration;

#[sunbird_sdk::plugin(
   settings: Options,
   tags: Hook,
   grants: [gateway],
   description: "Shows how much longer a timeout lasts when hovering its icon",
   version: "0.3.0",
   min_sunbird: "2026.12.24.1500",
   author: "hakuxyz, port of Valenced \"Show Timeout Duration\" by Palm",
)]
impl Plugin for ShowTimeoutDuration {
   async fn init() -> Result<(), String> {
      let all = Filter {
         channel: None,
         guild:   None,
         author:  None,
      };
      let subscriptions = vec![
         subscribe(Hook::MessageCreate.into(), Event::MessageCreate.name(), all)?,
         subscribe(Hook::MessageUpdate.into(), Event::MessageUpdate.name(), all)?,
         subscribe(Hook::MemberUpdate.into(), "GUILD_MEMBER_UPDATE", all)?,
      ];
      SUBSCRIPTIONS.set(subscriptions);
      place(Options::load().style)
   }

   async fn setting_changed(_key: OptionsKey, options: Options) {
      let _ = place(options.style);
   }

   async fn gateway_event(tag: Hook, payload: &Payload) {
      let json = payload.json();
      match tag {
         Hook::MessageCreate | Hook::MessageUpdate => {
            let (Some(id), Some(message)) = (payload.id(), Message::from_json(json)) else {
               return;
            };
            remember_message(id, &message, true);
         },
         Hook::MemberUpdate => {
            let Some(member) = Member::from_json(json) else {
               return;
            };
            STATE.with_borrow_mut(|state| remember_member(state, &member, None, None, true));
            redraw(None);
         },
         Hook::Tooltip | Hook::Header | Hook::Tick => {},
      }
   }

   fn render(tag: Hook, id: u64) -> Option<Rendered> {
      let at = now();
      let (end, name) = STATE.with_borrow_mut(|state| {
         let author = state.authors.get(&id);
         let end = author.and_then(|author| state.ends.get(&(author.guild?, author.user)).copied());
         if end.is_none() && state.read.insert(id) {
            defer(tag.into(), id);
         }
         let end = end.filter(|end| *end > at)?;
         let name = author.and_then(|author| author.name.clone());
         if !std::mem::replace(&mut state.ticking, true) {
            defer(Hook::Tick.into(), 0);
         }
         state.counted.insert(id);
         Some((end, name))
      })?;
      let left = left(end - at);
      let piece = match tag {
         Hook::Tooltip => {
            let name = name.as_deref().unwrap_or("This user");
            Piece {
               text:  format!("{name} has {left} remaining in timeout."),
               color: None,
               icons: Vec::new(),
            }
         },
         _ => {
            Piece {
               text:  left,
               color: Some(RED),
               // Desktop draws its own icon before the name.
               icons: if matches!(running_on(), Platform::Android | Platform::Ios) {
                  vec![Glyph {
                     art:   GlyphArt::Svg(CLOCK.to_owned()),
                     color: Some(RED),
                     uri:   Some(CLOCK_PNG.to_owned()),
                  }]
               } else {
                  Vec::new()
               },
            }
         },
      };
      Some(Rendered {
         pieces: vec![piece],
         tint:   None,
      })
   }

   async fn deferred(tag: Hook, id: u64) {
      if matches!(tag, Hook::Tick) {
         count_down().await;
         return;
      }
      if read_cache(id).await {
         redraw(Some(id));
      } else {
         STATE.with_borrow_mut(|state| {
            state.read.remove(&id);
         });
      }
   }
}
