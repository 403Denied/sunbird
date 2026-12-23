use phoenix_ui_mobile::{
   Node,
   Prop,
   Props,
   ViewKind,
   get_prop,
   mirror::{
      Created,
      Mirror,
   },
   prop,
   templates,
};
use phoenix_wire::Value;

use crate::patches::{
   Contribution,
   Draft,
   Handler,
   Outcome,
   Place,
   Rendered,
   aids::{
      self,
      MessagePart,
      message_part,
   },
   events::row_place,
   menu::SheetBody,
   profile::profile_avatar,
   tabs,
};

const DANGER: i64 = 4_294_475_386;
const MUTED: i64 = 4_288_059_294;
const DEFAULT_ICON: &str = "res://ic_mana_puzzle_piece_plus";

/// Where a contribution goes, next to one of Phoenix's own nodes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
   /// The chat header, left of search.
   Header,
   /// The message box, left of the emoji button.
   Composer,
   /// Under a message's content.
   Content,
   /// After a message's timestamp.
   Timestamp,
   /// A message's mark: after its timestamp, or without a header, in the
   /// gutter at the side of its text.
   Mark,
   /// The message long-press menu, above Delete.
   Action,
   /// The first rows of the message long-press menu.
   ActionTop,
   /// The menu a held channel or DM opens, above its last group.
   ChannelAction,
   /// The top of the same menu.
   ChannelActionTop,
   /// A server's menu, above its last group.
   ServerAction,
   /// The end of a profile's main tab.
   Profile,
   /// After the display name in a profile's header, drawing the member
   /// decorations.
   ProfileName,
   /// A tab after a profile's own tabs. Plugins add these; the page that goes
   /// with each is drawn at [`Target::TabPage`].
   Tab,
   /// The pages of profile tabs, after the profile's own pages.
   TabPage,
   /// After a user's name in the member list and the DM list.
   Member,
   /// After the author's name in a message header.
   Author,
   /// The expression sheet's search row, shown only on its GIFs tab.
   GifPicker,
   /// The account sheet, where you set your status, under its statuses.
   Status,
}

impl Target {
   pub const ALL: [Self; 18] = [
      Self::Header,
      Self::Composer,
      Self::Content,
      Self::Timestamp,
      Self::Mark,
      Self::Action,
      Self::ActionTop,
      Self::ChannelAction,
      Self::ChannelActionTop,
      Self::ServerAction,
      Self::Profile,
      Self::ProfileName,
      Self::Tab,
      Self::TabPage,
      Self::Member,
      Self::Author,
      Self::GifPicker,
      Self::Status,
   ];

   /// The target whose contributions this one draws.
   pub const fn drawn_by(self) -> Self {
      match self {
         Self::TabPage => Self::Tab,
         Self::ProfileName => Self::Member,
         other => other,
      }
   }

   pub fn matches(self, aid: &str) -> bool {
      match self {
         Self::Header => aid == aids::SEARCH_ENTRY,
         Self::Composer => aid == aids::COMPOSER_EXPRESSIONS,
         // A message without text has no content node, so its row stands in.
         Self::Content => {
            matches!(message_part(aid), Some((MessagePart::Content, _))) || aid == aids::MESSAGE_ROW
         },
         Self::Timestamp => matches!(message_part(aid), Some((MessagePart::Timestamp, _))),
         Self::Mark => {
            matches!(
               message_part(aid),
               Some((MessagePart::Timestamp | MessagePart::Content, _))
            )
         },
         Self::Action | Self::ActionTop => aid == aids::MESSAGE_ACTIONS,
         // Discord names nothing in this menu, so its sheet is the anchor.
         Self::ChannelAction | Self::ChannelActionTop => aid.is_empty(),
         Self::ServerAction => aid == aids::SERVER_MENU_BUTTON,
         Self::Profile | Self::ProfileName | Self::Tab | Self::TabPage => {
            aid == aids::PROFILE_TAB_PAGES
         },
         Self::Member => {
            aids::snowflake(aid, aids::MEMBER_ROW_PREFIX).is_some()
               || aids::snowflake(aid, aids::DM_ROW_PREFIX).is_some()
         },
         Self::Author => matches!(message_part(aid), Some((MessagePart::Author, _))),
         Self::GifPicker => aid == aids::EXPRESSION_SEARCH,
         Self::Status => aid == aids::STATUS_INVISIBLE,
      }
   }

   /// Where this target's nodes go for the anchor `id`.
   pub fn place(self, mirror: &Mirror, id: i32, aid: &str, seen: &Seen) -> Option<Placement> {
      match self {
         Self::Header | Self::Composer => {
            Some(Placement {
               parent: mirror.parent(id)?,
               before: Some(id),
               place:  Place::Screen,
            })
         },
         Self::Content if aid == aids::MESSAGE_ROW => place_without_text(mirror, id),
         Self::Content => {
            Some(Placement {
               parent: id,
               before: None,
               place:  Place::Message(message_part(aid)?.1.to_owned()),
            })
         },
         Self::Timestamp => {
            Some(Placement {
               parent: mirror.parent(id)?,
               before: None,
               place:  Place::Message(message_part(aid)?.1.to_owned()),
            })
         },
         Self::Mark => place_mark(mirror, id, aid),
         Self::Action => {
            let groups = *mirror.kids(id).last()?;
            let delete = mirror.kids(groups).iter().copied().find(|group| {
               mirror
                  .find_down(*group, &|aid| aid == aids::MESSAGE_DELETE, 2)
                  .is_some()
            });
            Some(Placement {
               parent: groups,
               before: delete,
               place:  seen.menu_on.clone().unwrap_or(Place::Screen),
            })
         },
         Self::ActionTop => {
            let first = *mirror.kids(*mirror.kids(id).last()?).first()?;
            Some(Placement {
               parent: first,
               before: mirror.kids(first).first().copied(),
               place:  seen.menu_on.clone().unwrap_or(Place::Screen),
            })
         },
         Self::ChannelAction | Self::ChannelActionTop | Self::ServerAction => {
            self.place_in_menu(mirror, id, seen.menu_on.clone()?)
         },
         Self::Profile => {
            // Phoenix nests the sections six levels under the pages row.
            let mut node = id;
            for _ in 0..6 {
               node = *mirror.kids(node).first()?;
            }
            Some(Placement {
               parent: node,
               before: None,
               place:  Place::User(seen.profile_user.clone()),
            })
         },
         Self::ProfileName => {
            let user = seen.profile_user.clone()?;
            after(mirror, profile_name(mirror, id)?, Place::User(Some(user)))
         },
         Self::Tab => {
            let strip = tab_row(mirror, id)?;
            Some(Placement {
               parent: strip.row,
               before: Some(strip.indicator),
               place:  Place::User(seen.profile_user.clone()),
            })
         },
         Self::TabPage => {
            Some(Placement {
               parent: *mirror.kids(id).first()?,
               before: None,
               place:  Place::User(seen.profile_user.clone()),
            })
         },
         Self::Member => {
            let place = match aids::snowflake(aid, aids::MEMBER_ROW_PREFIX) {
               Some(user) => Place::User(Some(user.to_owned())),
               None => Place::Channel(aids::snowflake(aid, aids::DM_ROW_PREFIX)?.to_owned()),
            };
            after(mirror, member_name(mirror, id, aid)?.0, place)
         },
         Self::Author => after(mirror, id, Place::Message(message_part(aid)?.1.to_owned())),
         Self::GifPicker => {
            Some(Placement {
               parent: mirror.parent(mirror.parent(id)?)?,
               before: None,
               place:  Place::Screen,
            })
         },
         Self::Status => after(mirror, statuses(mirror, id)?, Place::Screen),
      }
   }

   /// Where rows go in the menu on `place`, above its last group, which holds
   /// Leave Server in servers that are not yours, or at its top.
   fn place_in_menu(self, mirror: &Mirror, id: i32, place: Place) -> Option<Placement> {
      let groups = match (self, &place) {
         (Self::ChannelAction | Self::ChannelActionTop, Place::Channel(_)) => {
            channel_groups(mirror, id)?
         },
         (Self::ServerAction, Place::Guild(_)) => server_groups(mirror, id)?,
         _ => return None,
      };
      let (first, last) = (*mirror.kids(groups).first()?, *mirror.kids(groups).last()?);
      let top = self == Self::ChannelActionTop;
      mirror.has_kids(last).then_some(Placement {
         parent: groups,
         before: Some(if top { first } else { last }),
         place,
      })
   }

   /// Whether this target is a menu's rows, whose `visible` is asked each time
   /// one opens.
   pub const fn menu(self) -> bool {
      matches!(
         self,
         Self::ChannelAction | Self::ChannelActionTop | Self::ServerAction
      )
   }

   /// Whether drawing this target needs a plugin's `render` or `visible`.
   pub const fn evaluates(self) -> bool {
      matches!(
         self,
         Self::Content
            | Self::Timestamp
            | Self::Mark
            | Self::Profile
            | Self::ProfileName
            | Self::TabPage
            | Self::Member
            | Self::Author
      )
   }

   /// Whether this target is a sheet, drawn anew each time it opens, about
   /// something that may have changed since it was last open.
   pub const fn reopens(self) -> bool {
      self.menu() || matches!(self, Self::Action | Self::ActionTop | Self::Status)
   }

   /// The name in DM row `id` when it stretches across its row, as it does
   /// without tags, which would leave decorations at the row's far end.
   pub fn stretched_name(mirror: &Mirror, id: i32, aid: &str) -> Option<i32> {
      aids::snowflake(aid, aids::DM_ROW_PREFIX)?;
      match member_name(mirror, id, aid)? {
         (name, 2) => Some(name),
         _ => None,
      }
   }

   /// Whether this target's places are about a user, which its plugins get
   /// as `userId`.
   pub const fn decorates(self) -> bool {
      matches!(self, Self::Member | Self::Author)
   }
}

/// Whether there is text at or under `node`, at most six levels down.
fn has_text(mirror: &Mirror, node: i32) -> bool {
   mirror
      .search(node, 6, &|node| {
         (mirror.kind(node) == Some(&ViewKind::Text)).then_some(())
      })
      .is_some()
}

/// The display name of the profile whose tab pages are `pages`: the first
/// text in the block after the avatar's, at the nearest level that has one.
fn profile_name(mirror: &Mirror, pages: i32) -> Option<i32> {
   let mut avatar = profile_avatar(mirror, pages)?;
   loop {
      let parent = mirror.parent(avatar)?;
      let siblings = mirror.kids(parent);
      if let Some(at) = siblings.iter().position(|node| *node == avatar)
         && let Some(info) = siblings.get(at + 1)
         && let Some(heading) = mirror.kids(*info).first()
         && let Some(name) = mirror.kids(*heading).first().copied()
         && has_text(mirror, name)
      {
         return Some(name);
      }
      if mirror.accessibility_id(parent) == Some(aids::PROFILE_SCROLL) {
         return None;
      }
      avatar = parent;
   }
}

/// The display-name node in member or DM row `id`, and how deep it sits under
/// the row's content column.
///
/// Member rows hold `column > names > [name, tags…]` (depth 2). DM rows wrap
/// `names` in `top > [names, time]` (depth 3), or put plain `Text` directly in
/// `top` (depth 2). Stopping at `max_depth` keeps Nitro display-name wrapper
/// views intact so icons sit in `names` beside the wrapper rather than inside
/// its gradient layers.
fn member_name(mirror: &Mirror, id: i32, aid: &str) -> Option<(i32, usize)> {
   let max_depth = if aids::snowflake(aid, aids::DM_ROW_PREFIX).is_some() {
      3
   } else {
      2
   };
   let mut name = *mirror.kids(id).get(1)?;
   for depth in 0..max_depth {
      if mirror.kind(name) == Some(&ViewKind::Text) {
         return Some((name, depth));
      }
      name = *mirror.kids(name).first()?;
   }
   has_text(mirror, name).then_some((name, max_depth))
}

/// The groups of rows in a channel's menu:
/// `sheet > scroll > view > column > [header, groups]`.
fn channel_groups(mirror: &Mirror, sheet: i32) -> Option<i32> {
   let mut column = sheet;
   for _ in 0..3 {
      column = *mirror.kids(column).first()?;
   }
   match mirror.kids(column) {
      [_, .., groups] => Some(*groups),
      _ => None,
   }
}

/// The groups of rows in a server's menu:
/// `column > [view > header > [name, buttons > [.., button, ..]], groups]`.
fn server_groups(mirror: &Mirror, button: i32) -> Option<i32> {
   let header = mirror.parent(mirror.parent(mirror.parent(button)?)?)?;
   after(mirror, header, Place::Screen)?.before
}

/// The account sheet's section of statuses, which holds status row `id`:
/// `sections > [section > [header, frame > group > [status, divider, …]],
/// …]`. Another list's row with that id has no Online beside it, or sits in
/// another shape.
fn statuses(mirror: &Mirror, id: i32) -> Option<i32> {
   let group = mirror.parent(id)?;
   mirror
      .kids(group)
      .iter()
      .find(|row| mirror.accessibility_id(**row) == Some(aids::STATUS_ONLINE))?;
   let section = mirror.parent(mirror.parent(group)?)?;
   let [header, _] = mirror.kids(section) else {
      return None;
   };
   (mirror.kind(*header) == Some(&ViewKind::Text)).then_some(section)
}

/// Right after `node`, among its siblings.
fn after(mirror: &Mirror, node: i32, place: Place) -> Option<Placement> {
   let parent = mirror.parent(node)?;
   let siblings = mirror.kids(parent);
   let at = siblings.iter().position(|sibling| *sibling == node)?;
   Some(Placement {
      parent,
      before: siblings.get(at + 1).copied(),
      place,
   })
}

/// A tab's label: its text, under an inner view on 356207 (`tab > inner >
/// text`) and right under the tab on 358200 (`tab > text`).
pub fn tab_label(tab: &Node) -> Option<&Node> {
   let first = tab.kids.first()?;
   if first.kind == ViewKind::Text {
      Some(first)
   } else {
      first.kids.first()
   }
}

/// A profile pager's tab strip: Phoenix's tabs, where plugin tabs go, and the
/// selection indicator.
pub struct TabRow {
   /// The row holding Phoenix's tabs, which plugin tabs join.
   pub row:       i32,
   /// Phoenix's own tabs, in order.
   pub tabs:      Vec<i32>,
   /// The bar that slides under the selected tab, the row's last kid, which
   /// plugin tabs go before.
   pub indicator: i32,
   /// The horizontal scroller the strip sits in.
   pub strip:     Option<i32>,
}

/// The tab strip of the profile whose pages are `pager`.
///
/// `column > [tabs > stack > column > [strip > row > [tab…, indicator],
/// divider], frame > pager]` on 356207. 358200 moves the divider into the
/// strip, `strip > view > [row, divider]`. Read from structure alone, since
/// the tabs' own props may come in a later batch.
pub fn tab_row(mirror: &Mirror, pager: i32) -> Option<TabRow> {
   let frame = mirror.parent(pager)?;
   let siblings = mirror.kids(mirror.parent(frame)?);
   let at = siblings.iter().position(|sibling| *sibling == frame)?;
   let mut node = *siblings.get(at.checked_sub(1)?)?;
   for _ in 0..4 {
      node = *mirror.kids(node).first()?;
   }
   let strip = mirror.parent(node);
   if let [row, divider] = mirror.kids(node)
      && mirror.kids(*row).len() > 2
      && mirror.kids(*divider).is_empty()
   {
      node = *row;
   }
   let (indicator, tabs) = mirror.kids(node).split_last()?;
   if tabs.is_empty() {
      return None;
   }
   Some(TabRow {
      row: node,
      tabs: tabs.to_vec(),
      indicator: *indicator,
      strip,
   })
}

/// What the dispatches and batches showed about the screen.
#[derive(Default)]
pub struct Seen {
   /// What the menu that opens next is on: the row last held, or the server
   /// whose name was pressed.
   pub menu_on:      Option<Place>,
   pub profile_user: Option<String>,
}

pub struct Placement {
   pub parent: i32,
   /// The sibling the nodes go before, or the end.
   pub before: Option<i32>,
   pub place:  Place,
}

/// Phoenix's own nodes, snapshotted when they appear, so plugin nodes look
/// like their neighbours.
#[derive(Default)]
pub struct Templates {
   header:     Option<Node>,
   composer:   Option<Node>,
   timestamp:  Option<Node>,
   profile:    Option<Node>,
   /// A profile tab that is not selected, and the page width.
   tab:        Option<Node>,
   page_width: Option<Value>,
   /// The first text color on Phoenix's first page.
   page_text:  Option<i64>,
   /// The selected tab's text color.
   tab_color:  Option<i64>,
   /// The icons of the message menu's rows, by their accessibility id.
   icons:      std::collections::HashMap<String, String>,
}

/// A row of a menu sheet.
pub(super) struct MenuRow {
   pub(super) label:  String,
   pub(super) icon:   Option<String>,
   pub(super) danger: bool,
   pub(super) press:  Handler,
   pub(super) id:     Option<String>,
}

impl Templates {
   pub fn learn(&mut self, mirror: &Mirror, id: i32, aid: &str, created: &Created<'_>) {
      match aid {
         aids::SEARCH_ENTRY => self.header = mirror.snapshot(id, created),
         aids::COMPOSER_EXPRESSIONS => self.composer = mirror.snapshot(id, created),
         aids::PROFILE_TAB_PAGES => {
            self.learn_profile(mirror, id, created);
            self.learn_tabs(mirror, id, created);
         },
         _ if matches!(message_part(aid), Some((MessagePart::Timestamp, _)))
            && self.timestamp.is_none() =>
         {
            self.timestamp = mirror.snapshot(id, created);
         },
         _ if aid.starts_with(aids::MESSAGE_ROW_PREFIX) => {
            if let Some(icon) = mirror.snapshot(id, created).as_ref().and_then(first_image) {
               self.icons.insert(aid.to_owned(), icon);
            }
         },
         _ => {},
      }
   }

   /// A menu sheet like the message long-press one: `title` over optional
   /// `body` and `rows`.
   pub(super) fn menu(
      &self,
      title: Option<&str>,
      body: Option<&SheetBody>,
      rows: Vec<MenuRow>,
      dismiss: &Handler,
   ) -> Draft {
      let mut kids = Vec::new();
      if let Some(title) = title
         && let Some(sample) = templates()
            .button_row
            .kids
            .first()
            .and_then(|inner| inner.kids.get(1))
      {
         let mut head = text(&sample.props, &Rendered {
            text:  title.to_owned(),
            color: None,
            tint:  None,
            icons: Vec::new(),
            icon_tint: None,
         });
         head.set(Prop::MARGIN, Some(Value::Rect([4.0, 0.0, 4.0, 8.0])));
         head.set(prop!("fontWeight"), Some(Value::I32(700)));
         kids.push(head);
      }
      if let Some(body) = body {
         let mut content = Draft {
            kind:  ViewKind::Text,
            props: vec![
               (Prop::TEXT, Value::Str(body.text.clone())),
               (Prop::COLOR, Value::I64(0xFFF6_F6F7)),
               (Prop::FONT_SIZE, Value::F64(12.0)),
               (Prop::LINE_HEIGHT, Value::F64(16.0)),
               (prop!("fontWeight"), Value::I32(400)),
               (Prop::SELECTABLE, Value::Bool(true)),
            ],
            kids:  Vec::new(),
            press: None,
            src:   None,
         };
         if body.monospace {
            content.set(Prop::FONT_FAMILY, Some(Value::Str("monospace".to_owned())));
         }
         if body.highlight && body.text.len() <= 32 * 1024 {
            let spans = crate::highlight::js(&body.text)
               .into_iter()
               .map(|(kind, run)| {
                  let color = match kind {
                     crate::highlight::Kind::Plain => 0xFFF6_F6F7,
                     crate::highlight::Kind::Comment => 0xFF8B_949E,
                     crate::highlight::Kind::String => 0xFF7E_E787,
                     crate::highlight::Kind::Keyword => 0xFFFF_7B72,
                     crate::highlight::Kind::Number => 0xFF79_C0FF,
                  };
                  Value::Obj(vec![
                     (Prop::TEXT.key(), Value::Str(run.to_owned())),
                     (Prop::COLOR.key(), Value::I64(color)),
                  ])
               })
               .collect();
            content.set(prop!("spans"), Some(Value::Arr(spans)));
         }
         let scroll = Draft {
            kind:  ViewKind::Scroll,
            props: vec![
               (prop!("maxHeight"), Value::F64(420.0)),
               (prop!("panYieldsToScroll"), Value::Bool(true)),
            ],
            kids:  vec![content],
            press: None,
            src:   None,
         };
         let box_view = Draft {
            kind:  ViewKind::View,
            props: vec![
               (prop!("background"), Value::I64(0xFF14_1518)),
               (Prop::RADIUS, Value::F64(12.0)),
               (Prop::PADDING, Value::Rect([12.0, 10.0, 12.0, 10.0])),
               (Prop::MARGIN, Value::Rect([0.0, 0.0, 0.0, 12.0])),
            ],
            kids:  vec![scroll],
            press: None,
            src:   None,
         };
         kids.push(box_view);
      }
      kids.extend(self.group(rows));
      let mut sheet = Draft::from_node(&templates().sheet);
      sheet.press = Some(dismiss.clone());
      let mut groups = &mut sheet;
      while !groups.kids.is_empty() {
         groups = &mut groups.kids[0];
      }
      groups.kids = kids;
      sheet
   }

   fn learn_tabs(&mut self, mirror: &Mirror, pager: i32, created: &Created<'_>) {
      let page = mirror
         .kids(pager)
         .first()
         .and_then(|row| mirror.kids(*row).first());
      if let Some(width) = page
         .and_then(|page| created.get(page))
         .and_then(|(_, props)| get_prop(props, prop!("width")))
      {
         self.page_width = Some(width.clone());
      }
      if let Some(page) = page.and_then(|page| mirror.snapshot(*page, created)) {
         self.page_text = first_text_color(&page).or(self.page_text);
      }
      let Some(TabRow { tabs, .. }) = tab_row(mirror, pager) else {
         return;
      };
      let color = |tab: &Node| {
         match tab_label(tab).and_then(|text| get_prop(&text.props, Prop::COLOR)) {
            Some(Value::I64(color)) => Some(*color),
            Some(Value::I32(color)) => Some(i64::from(*color)),
            _ => None,
         }
      };
      for tab in &tabs {
         let Some(node) = mirror.snapshot(*tab, created) else {
            continue;
         };
         let selected = get_prop(&node.props, prop!("accessibilitySelected"));
         if matches!(selected, Some(Value::Bool(true))) {
            self.tab_color = color(&node).or(self.tab_color);
         } else if tab_label(&node).is_some() {
            self.tab = Some(node);
         }
      }
   }

   fn learn_profile(&mut self, mirror: &Mirror, id: i32, created: &Created<'_>) {
      let seen = Seen::default();
      let Some(placement) = Target::Profile.place(mirror, id, "", &seen) else {
         return;
      };
      let first = mirror
         .kids(placement.parent)
         .first()
         .and_then(|section| mirror.kids(*section).first());
      let Some(section) = first.and_then(|first| mirror.snapshot(*first, created)) else {
         return;
      };
      let shaped = section
         .kids
         .first()
         .is_some_and(|head| head.kind == ViewKind::Text)
         && section
            .kids
            .get(1)
            .and_then(|body| body.kids.first())
            .is_some_and(|text| text.kind == ViewKind::Text);
      if shaped {
         self.profile = Some(section);
      }
   }

   /// The nodes `contributions` draw at `place`. `outcome` answers what
   /// plugins already evaluated there, `None` while it is pending.
   #[expect(clippy::too_many_lines, reason = "one arm per target")]
   pub fn draw(
      &self,
      target: Target,
      contributions: &[&Contribution],
      place: &Place,
      outcome: &impl Fn(&Contribution) -> Option<Outcome>,
   ) -> Vec<Draft> {
      match target {
         Target::Header | Target::GifPicker => {
            Self::icon_buttons(self.header.as_ref(), contributions, place)
         },
         Target::Composer => Self::icon_buttons(self.composer.as_ref(), contributions, place),
         Target::Content | Target::Timestamp => {
            contributions
               .iter()
               .filter_map(|contribution| {
                  let Some(Outcome::Text(Some(rendered))) = outcome(contribution) else {
                     return None;
                  };
                  // A tint alone draws no line.
                  if rendered.text.is_empty() {
                     return None;
                  }
                  let mut node = text(&self.accessory_props(), &rendered);
                  if target == Target::Content {
                     node.set(Prop::MARGIN, Some(Value::Rect([0.0, 2.0, 0.0, 0.0])));
                  }
                  Some(node)
               })
               .collect()
         },
         Target::Mark => marks(contributions, place, outcome),
         Target::Action | Target::ChannelAction | Target::ChannelActionTop | Target::Status => {
            self.group(Self::action_rows(contributions, place, outcome))
         },
         Target::ServerAction => {
            without_icons(self.group(Self::action_rows(contributions, place, outcome)))
         },
         Target::ActionTop => {
            // In Discord's first group, so its own first row is never last.
            let mut kids = self.group_kids(Self::action_rows(contributions, place, outcome), false);
            if !kids.is_empty() {
               kids.push(Draft::from_node(&templates().divider));
            }
            kids
         },
         Target::Member | Target::Author | Target::ProfileName => {
            contributions
               .iter()
               .filter_map(|contribution| {
                  let Some(Outcome::Text(Some(rendered))) = outcome(contribution) else {
                     return None;
                  };
                  decoration(&rendered, target != Target::Author)
               })
               .collect()
         },
         Target::Tab => {
            let Some(tab) = &self.tab else {
               return Vec::new();
            };
            contributions
               .iter()
               .map(|contribution| tabs::tab(tab, contribution))
               .collect()
         },
         Target::TabPage => {
            contributions
               .iter()
               .map(|contribution| {
                  tabs::page(
                     self.page_width.clone(),
                     self.palette(),
                     contribution,
                     outcome(contribution),
                  )
               })
               .collect()
         },
         Target::Profile => {
            let Some(section) = &self.profile else {
               return Vec::new();
            };
            contributions
               .iter()
               .filter_map(|contribution| {
                  let Some(Outcome::Text(Some(rendered))) = outcome(contribution) else {
                     return None;
                  };
                  let mut node = Draft::from_node(section);
                  let mut head = text(&section.kids[0].props, &Rendered {
                     text:  contribution.label.clone(),
                     color: None,
                     tint:  None,
                     icons: Vec::new(),
                     icon_tint: None,
                  });
                  head.set(
                     Prop::ACCESSIBILITY_LABEL,
                     Some(Value::Str(contribution.label.clone())),
                  );
                  let body = text(&section.kids[1].kids[0].props, &rendered);
                  node.kids.truncate(2);
                  node.kids[0] = head;
                  node.kids[1].kids = vec![body];
                  Some(node)
               })
               .collect()
         },
      }
   }

   fn icon_buttons(
      template: Option<&Node>,
      contributions: &[&Contribution],
      place: &Place,
   ) -> Vec<Draft> {
      let Some(template) = template else {
         return Vec::new();
      };
      contributions
         .iter()
         .map(|contribution| {
            let mut button = Draft::from_node(template);
            button.set(
               Prop::ACCESSIBILITY_ID,
               Some(Value::Str(format!(
                  "phoenix.{}.{}",
                  contribution.plugin, contribution.id.0
               ))),
            );
            button.set(
               Prop::ACCESSIBILITY_LABEL,
               Some(Value::Str(contribution.label.clone())),
            );
            if let Some(image) = button.kids.first_mut() {
               if let Some(icon) = &contribution.icon {
                  image.set(Prop::URI, Some(Value::Str(icon.clone())));
               }
               if let Some(tint) = contribution.tint {
                  image.set(Prop::TINT, Some(Value::I64(tint)));
               }
            }
            button.press = Some(Handler::Press {
               contribution: contribution.id,
               place:        place.clone(),
               dismiss:      false,
            });
            button
         })
         .collect()
   }

   fn action_rows(
      contributions: &[&Contribution],
      place: &Place,
      outcome: &impl Fn(&Contribution) -> Option<Outcome>,
   ) -> Vec<MenuRow> {
      contributions
         .iter()
         .filter(|contribution| {
            !contribution.conditional || matches!(outcome(contribution), Some(Outcome::Shown(true)))
         })
         .map(|contribution| {
            MenuRow {
               label:  contribution.label.clone(),
               icon:   contribution.icon.clone(),
               danger: contribution.danger,
               press:  Handler::Press {
                  contribution: contribution.id,
                  place:        place.clone(),
                  dismiss:      true,
               },
               id:     Some(format!(
                  "phoenix.{}.{}",
                  contribution.plugin, contribution.id.0
               )),
            }
         })
         .collect()
   }

   /// `rows` in one rounded group, styled like the message menu's rows.
   fn group(&self, rows: Vec<MenuRow>) -> Vec<Draft> {
      if rows.is_empty() {
         return Vec::new();
      }
      let mut group = Draft::from_node(&templates().group);
      group.kids = self.group_kids(rows, true);
      vec![group]
   }

   /// A group's `rows` and the lines between them, the last one rounded when
   /// the group `ends` there.
   fn group_kids(&self, rows: Vec<MenuRow>, ends: bool) -> Vec<Draft> {
      let layouts = templates();
      let count = rows.len();
      let mut kids = Vec::new();
      for (index, entry) in rows.into_iter().enumerate() {
         let mut draft = Draft::from_node(&layouts.button_row);
         for corner in [
            Prop::RADIUS,
            Prop::RADIUS_TOP_LEFT,
            Prop::RADIUS_TOP_RIGHT,
            Prop::RADIUS_BOTTOM_LEFT,
            Prop::RADIUS_BOTTOM_RIGHT,
         ] {
            draft.set(corner, None);
         }
         let round = Some(Value::F64(12.0));
         if count == 1 && ends {
            draft.set(Prop::RADIUS, round);
         } else if index == 0 {
            draft.set(Prop::RADIUS_TOP_LEFT, round.clone());
            draft.set(Prop::RADIUS_TOP_RIGHT, round);
         } else if index == count - 1 && ends {
            draft.set(Prop::RADIUS_BOTTOM_LEFT, round.clone());
            draft.set(Prop::RADIUS_BOTTOM_RIGHT, round);
         }
         draft.set(Prop::ACCESSIBILITY_ID, entry.id.map(Value::Str));
         draft.set(
            Prop::ACCESSIBILITY_LABEL,
            Some(Value::Str(entry.label.clone())),
         );
         let inner = &mut draft.kids[0];
         // The settings row ends in a chevron that menu rows lack.
         inner.kids.truncate(2);
         // An icon without a scheme names a message menu row to borrow it from.
         let icon = match entry.icon.as_deref() {
            Some(icon) if !icon.contains("://") => {
               self.icons.get(icon).map_or(DEFAULT_ICON, String::as_str)
            },
            Some(icon) => icon,
            None => DEFAULT_ICON,
         };
         inner.kids[0].set(Prop::URI, Some(Value::Str(icon.to_owned())));
         inner.kids[1].set(Prop::TEXT, Some(Value::Str(entry.label.clone())));
         if entry.danger {
            inner.kids[1].set(Prop::COLOR, Some(Value::I64(DANGER)));
            inner.kids[0].set(Prop::TINT, Some(Value::I64(DANGER)));
         }
         draft.press = Some(entry.press);
         if index > 0 {
            kids.push(Draft::from_node(&layouts.divider));
         }
         kids.push(draft);
      }
      kids
   }

   /// Resolves a menu icon name: a URI with `://` passes through; an
   /// accessibility id borrows the icon learned from the message action menu.
   pub(super) fn resolve_icon<'a>(&'a self, icon: Option<&'a str>) -> &'a str {
      match icon {
         Some(icon) if !icon.contains("://") => {
            self.icons.get(icon).map_or(DEFAULT_ICON, String::as_str)
         },
         Some(icon) => icon,
         None => DEFAULT_ICON,
      }
   }

   /// The colors of Phoenix's first profile page.
   pub fn palette(&self) -> tabs::Palette {
      tabs::Palette {
         text:  self.page_text.unwrap_or(tabs::TEXT),
         muted: self.tab_colors().1,
      }
   }

   /// A plugin tab's text color when selected, and when not.
   pub fn tab_colors(&self) -> (i64, i64) {
      let label = self.tab.as_ref().and_then(tab_label);
      let unselected = label
         .and_then(|text| {
            match get_prop(&text.props, Prop::COLOR) {
               Some(Value::I64(color)) => Some(*color),
               Some(Value::I32(color)) => Some(i64::from(*color)),
               _ => None,
            }
         })
         .unwrap_or(tabs::MUTED);
      // 358200 lights the selected label in its `worklet`, every label keeping
      // the unselected color in `color`: the profile theme's text, dimmed
      // by alpha. Selected is that text at full opacity.
      if label.is_some_and(|text| get_prop(&text.props, prop!("worklet")).is_some()) {
         return (unselected | 0xFF00_0000, unselected);
      }
      (self.tab_color.unwrap_or(tabs::ACCENT), unselected)
   }

   /// The timestamp's text style without its placement, or a fallback.
   fn accessory_props(&self) -> Props {
      const DROPPED: [Prop; 7] = [
         Prop::ACCESSIBILITY_ID,
         Prop::ACCESSIBILITY_LABEL,
         prop!("accessibilityHidden"),
         prop!("maxLines"),
         Prop::MARGIN,
         prop!("gravity"),
         Prop::ON,
      ];
      self.timestamp.as_ref().map_or_else(
         || {
            vec![
               (Prop::COLOR, Value::I64(MUTED)),
               (Prop::FONT_SIZE, Value::F64(12.0)),
               (prop!("fontWeight"), Value::I32(500)),
            ]
         },
         |timestamp| {
            timestamp
               .props
               .iter()
               .filter(|(key, _)| !DROPPED.contains(key))
               .cloned()
               .collect()
         },
      )
   }
}

/// `groups` of rows like the server menu's, whose rows have no icons.
fn without_icons(mut groups: Vec<Draft>) -> Vec<Draft> {
   for row in groups.iter_mut().flat_map(|group| &mut group.kids) {
      if row.press.is_some() {
         row.kids[0].kids.remove(0);
      } else {
         row.set(Prop::PADDING, Some(Value::Rect([12.0, 0.0, 0.0, 0.0])));
      }
   }
   groups
}

fn first_image(node: &Node) -> Option<String> {
   if node.kind == ViewKind::Image
      && let Some(Value::Str(uri)) = get_prop(&node.props, Prop::URI)
   {
      return Some(uri.clone());
   }
   node.kids.iter().find_map(first_image)
}

fn first_text_color(node: &Node) -> Option<i64> {
   if node.kind == ViewKind::Text {
      match get_prop(&node.props, Prop::COLOR) {
         Some(Value::I64(color)) => return Some(*color),
         Some(Value::I32(color)) => return Some(i64::from(*color)),
         _ => {},
      }
   }
   node.kids.iter().find_map(first_text_color)
}

/// A decoration's icons in a row, or with `text` and no icons, its text.
fn decoration(rendered: &Rendered, text: bool) -> Option<Draft> {
   const SIZE: f64 = 16.0;
   let draft = |kind, props| {
      Draft {
         kind,
         props,
         kids: Vec::new(),
         press: None,
         src: None,
      }
   };
   if rendered.icons.is_empty() {
      if !text || rendered.text.is_empty() {
         return None;
      }
      let mut props = vec![
         (Prop::TEXT, Value::Str(rendered.text.clone())),
         (Prop::FONT_SIZE, Value::F64(12.0)),
         (prop!("maxLines"), Value::I32(1)),
      ];
      if let Some(color) = rendered.color {
         props.push((Prop::COLOR, Value::I64(color)));
      }
      return Some(draft(ViewKind::Text, props));
   }
   let mut row = draft(ViewKind::View, vec![
      (prop!("direction"), Value::Str("row".to_owned())),
      (prop!("gap"), Value::F64(2.0)),
      (prop!("align"), Value::Str("center".to_owned())),
   ]);
   row.kids = rendered
      .icons
      .iter()
      .map(|uri| {
         draft(ViewKind::Image, vec![
            (Prop::URI, Value::Str(uri.clone())),
            (prop!("width"), Value::F64(SIZE)),
            (Prop::HEIGHT, Value::F64(SIZE)),
            (prop!("scale"), Value::Str("fit".to_owned())),
         ])
      })
      .collect();
   Some(row)
}

/// Where the lines under a message's text go in message row `row` when the
/// message has none: under its header, or first in a row without one. `None`
/// when the row has text to hang them on.
fn place_without_text(mirror: &Mirror, row: i32) -> Option<Placement> {
   const DEPTH: usize = 8;
   let part = |wanted| {
      mirror.find_down(
         row,
         &|aid| message_part(aid).is_some_and(|(part, _)| part == wanted),
         DEPTH,
      )
   };
   if part(MessagePart::Content).is_some() {
      return None;
   }
   if let Some(timestamp) = part(MessagePart::Timestamp) {
      // column > [header > [name, timestamp], media]
      let header = mirror.parent(timestamp)?;
      let column = mirror.parent(header)?;
      let (_, id) = message_part(mirror.accessibility_id(timestamp)?)?;
      return Some(Placement {
         parent: column,
         before: mirror
            .kids(column)
            .iter()
            .copied()
            .skip_while(|kid| *kid != header)
            .nth(1),
         place:  Place::Message(id.to_owned()),
      });
   }
   // row > [flash, line > [gutter, column > [media]]]
   let list = mirror.parent(row)?;
   let place = row_place(mirror, list, mirror.row_index(list, row)?)?;
   let plain =
      |id: i32| mirror.kind(id) == Some(&ViewKind::View) && mirror.accessibility_id(id).is_none();
   let line = mirror.kids(row).iter().copied().find(|kid| plain(*kid))?;
   let [gutter, column] = *mirror.kids(line) else {
      return None;
   };
   (plain(gutter) && mirror.kids(gutter).is_empty() && plain(column)).then(|| {
      Placement {
         parent: column,
         before: mirror.kids(column).first().copied(),
         place,
      }
   })
}

/// Where a message's mark goes for the anchor `id`: after its timestamp, or
/// in the gutter beside its text where the row has no header.
fn place_mark(mirror: &Mirror, id: i32, aid: &str) -> Option<Placement> {
   let (part, message) = message_part(aid)?;
   let place = Place::Message(message.to_owned());
   if part == MessagePart::Timestamp {
      return Some(Placement {
         parent: mirror.parent(id)?,
         before: None,
         place,
      });
   }
   // `row > [gutter, column > [content]]`, where a row with a header has the
   // avatar, and its mark after the timestamp.
   let column = mirror.parent(id)?;
   let gutter = *mirror.kids(mirror.parent(column)?).first()?;
   (gutter != column
      && mirror.kind(gutter) == Some(&ViewKind::View)
      && mirror.accessibility_id(gutter).is_none()
      && mirror.kids(gutter).is_empty())
   .then_some(Placement {
      parent: gutter,
      before: None,
      place,
   })
}

/// The marks `contributions` draw on a message.
fn marks(
   contributions: &[&Contribution],
   place: &Place,
   outcome: &impl Fn(&Contribution) -> Option<Outcome>,
) -> Vec<Draft> {
   contributions
      .iter()
      .filter_map(|contribution| {
         let Some(Outcome::Text(Some(rendered))) = outcome(contribution) else {
            return None;
         };
         let mut mark = mark(&rendered)?;
         if !super::wasm::takes_taps(contribution.id) {
            return Some(mark);
         }
         let label = [&rendered.text, &contribution.label]
            .into_iter()
            .find(|text| !text.trim().is_empty())
            .unwrap_or(&contribution.plugin);
         mark.set(Prop::ACCESSIBILITY_LABEL, Some(Value::Str(label.clone())));
         // Expand the 16dp icon to a 48dp touch target without moving the row.
         mark.set(prop!("hitSlop"), Some(Value::F64(16.0)));
         Some(tabs::pressable(mark, Handler::Press {
            contribution: contribution.id,
            place:        place.clone(),
            dismiss:      false,
         }))
      })
      .collect()
}

/// A message's mark: its icons, filled with its color.
fn mark(rendered: &Rendered) -> Option<Draft> {
   let mut row = decoration(rendered, false)?;
   if let Some(tint) = rendered.icon_tint {
      for icon in &mut row.kids {
         icon.set(Prop::TINT, Some(Value::I64(tint)));
      }
   }
   Some(row)
}

pub fn text(props: &Props, rendered: &Rendered) -> Draft {
   let mut node = Draft {
      kind:  ViewKind::Text,
      props: props.clone(),
      kids:  Vec::new(),
      press: None,
      src:   None,
   };
   node.set(prop!("spans"), None);
   node.set(Prop::TEXT, Some(Value::Str(rendered.text.clone())));
   if let Some(color) = rendered.color {
      node.set(Prop::COLOR, Some(Value::I64(color)));
   }
   node
}

#[cfg(test)]
mod tests {
   use phoenix_ui_mobile::Op;

   use super::*;

   fn kids(id: i32, ids: &[i32]) -> Op {
      Op::Children {
         id,
         ids: ids.to_vec(),
      }
   }

   fn view(id: i32) -> Op {
      create(id, ViewKind::View, None)
   }

   #[test]
   fn places_rows_in_the_menus_of_channels_and_servers() {
      let mut mirror = Mirror::default();
      let ops = [
         Op::Root { id: 1 },
         view(1),
         // sheet > scroll > view > column > [header, groups > [first, last]]
         create(10, ViewKind::Sheet, None),
         create(11, ViewKind::Scroll, None),
         view(12),
         view(13),
         view(14),
         view(15),
         view(16),
         view(17),
         view(18),
         kids(10, &[11]),
         kids(11, &[12]),
         kids(12, &[13]),
         kids(13, &[14, 15]),
         kids(15, &[16, 17]),
         kids(17, &[18]),
         // column > [view > header > [name, buttons > [button]],
         // groups > [first, last]]
         view(20),
         view(21),
         view(28),
         view(29),
         create(22, ViewKind::Flow, None),
         create(23, ViewKind::View, Some(aids::SERVER_MENU_BUTTON)),
         view(24),
         view(25),
         view(26),
         view(27),
         kids(20, &[21, 24]),
         kids(21, &[28]),
         kids(28, &[29, 22]),
         kids(22, &[23]),
         kids(24, &[25, 26]),
         kids(26, &[27]),
         kids(1, &[10, 20]),
      ];
      mirror.apply(&ops, true);
      let on = |place| {
         Seen {
            menu_on:      Some(place),
            profile_user: None,
         }
      };
      let channel = on(Place::Channel("5".to_owned()));
      let server = on(Place::Guild(None));

      let placed = Target::ChannelAction
         .place(&mirror, 10, "", &channel)
         .unwrap();
      assert_eq!((placed.parent, placed.before), (15, Some(17)));
      let aid = aids::SERVER_MENU_BUTTON;
      let placed = Target::ServerAction
         .place(&mirror, 23, aid, &server)
         .unwrap();
      assert_eq!((placed.parent, placed.before), (24, Some(26)));

      // Other sheets look like a channel's, so they need a held channel.
      assert!(
         Target::ChannelAction
            .place(&mirror, 10, "", &server)
            .is_none()
      );
      assert!(
         Target::ServerAction
            .place(&mirror, 23, aid, &channel)
            .is_none()
      );

      let placed = Target::ChannelActionTop
         .place(&mirror, 10, "", &channel)
         .unwrap();
      assert_eq!((placed.parent, placed.before), (15, Some(16)));
   }

   fn create(id: i32, kind: ViewKind, aid: Option<&str>) -> Op {
      let props = aid.map_or_else(Vec::new, |aid| {
         vec![(Prop::ACCESSIBILITY_ID, Value::Str(aid.to_owned()))]
      });
      Op::Create { id, kind, props }
   }

   #[test]
   fn places_dm_row_after_plain_and_nitro_names() {
      let mut mirror = Mirror::default();
      let ops = [
         Op::Root { id: 1 },
         create(1, ViewKind::View, None),
         // Plain DM row: dm.row > [avatar, col > [top > [names > [Text], time], sub]]
         create(10, ViewKind::View, Some("dm.row:100000000000000001")),
         create(11, ViewKind::View, None),
         create(12, ViewKind::View, None),
         create(13, ViewKind::View, None),
         create(14, ViewKind::View, None),
         create(15, ViewKind::Text, None),
         create(16, ViewKind::Text, None),
         create(17, ViewKind::View, None),
         kids(10, &[11, 12]),
         kids(12, &[13, 17]),
         kids(13, &[14, 16]),
         kids(14, &[15]),
         // Nitro DM row with a guild tag:
         // names > [styled_wrap > frame > stack > [glow > Text, Text], tag]
         create(20, ViewKind::View, Some("dm.row:100000000000000002")),
         create(21, ViewKind::View, None),
         create(22, ViewKind::View, None),
         create(23, ViewKind::View, None),
         create(24, ViewKind::View, None),
         create(25, ViewKind::View, None),
         create(26, ViewKind::View, None),
         create(27, ViewKind::View, None),
         create(28, ViewKind::View, None),
         create(29, ViewKind::Text, None),
         create(30, ViewKind::Text, None),
         create(31, ViewKind::View, None),
         create(32, ViewKind::Text, None),
         create(33, ViewKind::Text, None),
         kids(20, &[21, 22]),
         kids(22, &[23, 33]),
         kids(23, &[24, 32]),
         kids(24, &[25, 31]),
         kids(25, &[26]),
         kids(26, &[27]),
         kids(27, &[28, 30]),
         kids(28, &[29]),
         // Nitro server member row: col > names > [styled_wrap > frame > Text, tag]
         create(
            40,
            ViewKind::View,
            Some("channel.details.member:100000000000000003"),
         ),
         create(41, ViewKind::View, None),
         create(42, ViewKind::View, None),
         create(43, ViewKind::View, None),
         create(44, ViewKind::View, None),
         create(45, ViewKind::View, None),
         create(46, ViewKind::Text, None),
         create(47, ViewKind::View, None),
         kids(40, &[41, 42]),
         kids(42, &[43]),
         kids(43, &[44, 47]),
         kids(44, &[45]),
         kids(45, &[46]),
         kids(1, &[10, 20, 40]),
      ];
      mirror.apply(&ops, true);
      let seen = Seen::default();

      let plain = Target::Member
         .place(&mirror, 10, "dm.row:100000000000000001", &seen)
         .unwrap();
      assert_eq!(plain.parent, 14);
      assert_eq!(plain.before, None);

      let nitro_dm = Target::Member
         .place(&mirror, 20, "dm.row:100000000000000002", &seen)
         .unwrap();
      assert_eq!(nitro_dm.parent, 24);
      assert_eq!(nitro_dm.before, Some(31));

      let nitro_member = Target::Member
         .place(
            &mirror,
            40,
            "channel.details.member:100000000000000003",
            &seen,
         )
         .unwrap();
      assert_eq!(nitro_member.parent, 43);
      assert_eq!(nitro_member.before, Some(47));
   }

   #[test]
   fn places_rows_under_the_statuses_of_the_account_sheet() {
      let mut mirror = Mirror::default();
      let ops = [
         Op::Root { id: 1 },
         view(1),
         // sections > [section > [header, frame > group > [online, divider,
         // invisible]], accounts]
         view(10),
         view(11),
         create(12, ViewKind::Text, None),
         view(13),
         view(14),
         create(15, ViewKind::View, Some(aids::STATUS_ONLINE)),
         view(16),
         create(17, ViewKind::View, Some(aids::STATUS_INVISIBLE)),
         view(18),
         kids(14, &[15, 16, 17]),
         kids(13, &[14]),
         kids(11, &[12, 13]),
         kids(10, &[11, 18]),
         // Another list with a row of the same id, and no Online beside it.
         view(20),
         view(21),
         create(22, ViewKind::Text, None),
         view(23),
         view(24),
         create(25, ViewKind::View, Some(aids::STATUS_INVISIBLE)),
         kids(24, &[25]),
         kids(23, &[24]),
         kids(21, &[22, 23]),
         kids(20, &[21]),
         kids(1, &[10, 20]),
      ];
      mirror.apply(&ops, true);
      let seen = Seen::default();

      assert!(Target::Status.matches(aids::STATUS_INVISIBLE));
      assert!(!Target::Status.matches(aids::STATUS_ONLINE));
      let placed = Target::Status
         .place(&mirror, 17, aids::STATUS_INVISIBLE, &seen)
         .unwrap();
      assert_eq!(placed.parent, 10);
      assert_eq!(placed.before, Some(18));
      assert_eq!(placed.place, Place::Screen);
      assert!(
         Target::Status
            .place(&mirror, 25, aids::STATUS_INVISIBLE, &seen)
            .is_none()
      );
   }

   #[test]
   fn places_a_mark_after_the_timestamp_or_in_the_gutter() {
      let mut mirror = Mirror::default();
      let ops = [
         Op::Root { id: 1 },
         create(1, ViewKind::View, None),
         // With a header:
         // row > [avatar > [image], column > [line > [name, time], content]]
         create(10, ViewKind::View, None),
         create(11, ViewKind::View, Some("message.avatar:100000000000000001")),
         create(12, ViewKind::Image, None),
         create(13, ViewKind::View, None),
         create(14, ViewKind::View, None),
         create(15, ViewKind::Text, Some("message.author:100000000000000001")),
         create(16, ViewKind::Text, Some("message.timestamp:100000000000000001")),
         create(17, ViewKind::View, Some("message.content:100000000000000001")),
         kids(10, &[11, 13]),
         kids(11, &[12]),
         kids(13, &[14, 17]),
         kids(14, &[15, 16]),
         // Without one: row > [gutter, column > [content]]
         create(20, ViewKind::View, None),
         create(21, ViewKind::View, None),
         create(22, ViewKind::View, None),
         create(23, ViewKind::View, Some("message.content:100000000000000002")),
         kids(20, &[21, 22]),
         kids(22, &[23]),
         kids(1, &[10, 20]),
      ];
      mirror.apply(&ops, true);
      let seen = Seen::default();

      let header = Target::Mark
         .place(&mirror, 16, "message.timestamp:100000000000000001", &seen)
         .unwrap();
      assert_eq!(header.parent, 14);
      assert_eq!(header.before, None);
      assert_eq!(header.place, Place::Message("100000000000000001".to_owned()));
      // Its content draws no second mark.
      assert!(
         Target::Mark
            .place(&mirror, 17, "message.content:100000000000000001", &seen)
            .is_none()
      );

      let gutter = Target::Mark
         .place(&mirror, 23, "message.content:100000000000000002", &seen)
         .unwrap();
      assert_eq!(gutter.parent, 21);
      assert_eq!(gutter.before, None);
      assert_eq!(gutter.place, Place::Message("100000000000000002".to_owned()));
   }
}
