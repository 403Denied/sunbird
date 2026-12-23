//! The one dependency a Sunbird wasm plugin needs. `sunbird_sdk::plugin` and
//! the derives expand to paths through this crate, so a plugin's
//! `wit-bindgen` and allocator always match the SDK's.
//!
//! The interface passes gateway events, tweaks, API endpoints, mount slots,
//! decoration places and account switches by name, so a new one never changes
//! it and plugins built before it keep loading. [`Event`], [`Tweak`], [`Api`],
//! [`Slot`], [`Decoration`] and [`AccountSwitch`] type the names this SDK
//! knows, and [`SendOp`] the opcodes.

pub use sunbird_sdk_macros::{
   Choice,
   FromJson,
   Settings,
   Tag,
   ToJson,
   plugin,
};
#[doc(hidden)]
pub use talc;
#[doc(hidden)]
pub use wit_bindgen;

macro_rules! names {
   ($(#[$meta:meta])* $name:ident { $($(#[$doc:meta])* $variant:ident = $text:literal,)* }) => {
      $(#[$meta])*
      #[derive(Clone, Copy, Debug, PartialEq, Eq)]
      #[non_exhaustive]
      pub enum $name {
         $($(#[$doc])* $variant,)*
      }

      impl $name {
         /// The name the host takes.
         #[must_use]
         pub const fn name(self) -> &'static str {
            match self {
               $(Self::$variant => $text,)*
            }
         }
      }

      impl std::str::FromStr for $name {
         type Err = ();

         fn from_str(name: &str) -> Result<Self, ()> {
            match name {
               $($text => Ok(Self::$variant),)*
               _ => Err(()),
            }
         }
      }
   };
}

names! {
   /// Gateway events by dispatch name, for `gateway.subscribe`, `rewrite.intercept` and
   /// `rewrite.enqueue`. Any other name in the running build's registry works too.
   Event {
      Ready = "READY",
      ReadySupplemental = "READY_SUPPLEMENTAL",
      UserUpdate = "USER_UPDATE",
      UserSettingsProtoUpdate = "USER_SETTINGS_PROTO_UPDATE",
      PresenceUpdate = "PRESENCE_UPDATE",
      MessageCreate = "MESSAGE_CREATE",
      MessageUpdate = "MESSAGE_UPDATE",
      MessageDelete = "MESSAGE_DELETE",
      MessageDeleteBulk = "MESSAGE_DELETE_BULK",
      GuildCreate = "GUILD_CREATE",
      GuildDelete = "GUILD_DELETE",
      GuildMemberUpdate = "GUILD_MEMBER_UPDATE",
      GuildEmojisUpdate = "GUILD_EMOJIS_UPDATE",
      GuildStickersUpdate = "GUILD_STICKERS_UPDATE",
      ChannelCreate = "CHANNEL_CREATE",
      ChannelUpdate = "CHANNEL_UPDATE",
      ChannelDelete = "CHANNEL_DELETE",
      RelationshipAdd = "RELATIONSHIP_ADD",
      RelationshipUpdate = "RELATIONSHIP_UPDATE",
      RelationshipRemove = "RELATIONSHIP_REMOVE",
      TypingStart = "TYPING_START",
      VoiceStateUpdate = "VOICE_STATE_UPDATE",
      VoiceStateUpdateBatch = "VOICE_STATE_UPDATE_BATCH",
      PassiveUpdateV2 = "PASSIVE_UPDATE_V2",
      CallCreate = "CALL_CREATE",
      CallDelete = "CALL_DELETE",
   }
}

/// Opcodes of frames the client sends, for `gateway_send::intercept`. Any other
/// opcode works too, except Identify (2) and Resume (6), which carry the
/// session's credentials.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SendOp {
   Heartbeat,
   PresenceUpdate,
   VoiceStateUpdate,
   RequestGuildMembers,
}

impl SendOp {
   /// The opcode the host takes.
   #[must_use]
   pub const fn op(self) -> u32 {
      match self {
         Self::Heartbeat => 1,
         Self::PresenceUpdate => 3,
         Self::VoiceStateUpdate => 4,
         Self::RequestGuildMembers => 8,
      }
   }
}

impl TryFrom<u32> for SendOp {
   type Error = u32;

   fn try_from(op: u32) -> Result<Self, u32> {
      match op {
         1 => Ok(Self::Heartbeat),
         3 => Ok(Self::PresenceUpdate),
         4 => Ok(Self::VoiceStateUpdate),
         8 => Ok(Self::RequestGuildMembers),
         other => Err(other),
      }
   }
}

names! {
   /// Switches that stay on while any plugin holds them, for `tweaks.take` and switch settings.
   /// Desktop has most of them, phones have `NoHaptics`.
   Tweak {
      HideFriendRequestCount = "hide-friend-request-count",
      HideMessageRequestCount = "hide-message-request-count",
      /// The solo DM call disconnect after 3 minutes.
      KeepDmCalls = "keep-dm-calls",
      /// The guild AFK move and disconnect.
      NoAfkMove = "no-afk-move",
      /// Avatars opened in the media viewer can be copied and saved.
      SaveAvatars = "save-avatars",
      /// Images, image links and videos offer Discord's native GIF favorite
      /// star: inline on Windows and x86-64 Linux, in the media viewer on
      /// Android.
      FavoriteMedia = "favorite-media",
      CollapseChannels = "collapse-channels",
      /// Open server folders show in a column beside the server rail, each under its own
      /// tile, and the rail keeps only the tiles. Desktop only.
      FolderColumn = "folder-column",
      /// The server rail runs across the top of the window, with the channels and the chat
      /// below it. [`horizontal_servers`] names the other looks. Desktop only.
      HorizontalServers = "horizontal-servers",
      /// Profile popouts draw every role in their list, not just the ones that fit.
      ExpandProfileRoles = "expand-profile-roles",
      /// Forwarding to one destination keeps the current channel open.
      StayAfterForward = "stay-after-forward",
      /// Discord's own Delete on a message deletes it without asking, as it does on Desktop
      /// with Shift held. Requires the `discord_write` grant.
      NoDeleteConfirm = "no-delete-confirm",
      /// Stops F1 from opening Discord's help page.
      NoF1 = "no-f1",
      /// A clicked mention of someone Discord has not loaded fetches their
      /// profile in place of "You don't have access to this link". Desktop
      /// opens the profile popout, which fetches it. Mobile fetches it and
      /// hands it to response hooks, so the mention can redraw.
      OpenUnloadedUsers = "open-unloaded-users",
      /// Every reaction you add is a super reaction. Desktop only.
      SuperReactions = "super-reactions",
      NoHaptics = "no-haptics",
      SpotifyKeepPlayingInVoice = "spotify-keep-playing-in-voice",
      SpotifyKeepActivityWhenIdle = "spotify-keep-activity-when-idle",
      /// Discord offers Listen Along on a free Spotify account, from its next
      /// start. Desktop only.
      SpotifyFreeListenAlong = "spotify-free-listen-along",
      /// Go Live offers its Nitro and boost tiers (1080p, 1440p, Source, 60 FPS).
      UnlockStreamQuality = "unlock-stream-quality",
      /// Wheel scrolling in the message and DM lists goes as far per line as in Settings,
      /// following Discord's zoom. Linux only.
      WheelLineHeight = "wheel-line-height",
      /// A middle click scrolls the box under it toward the pointer, faster the further the
      /// pointer goes, until the next click, or until the button is let go after a drag.
      /// x86-64 and macOS.
      MiddleClickAutoscroll = "middle-click-autoscroll",
      /// The compositor draws the window's titlebar and frame, and Discord drops its own window
      /// buttons. Applies to windows opened after it is taken, so from the next start. Linux only.
      NativeTitlebar = "native-titlebar",
      /// New and deleted messages appear and disappear without fading.
      /// x86-64 only.
      NoAnimationMessageFade = "no-animation-message-fade",
      /// User mentions in messages take the member's role color, text and pill, as
      /// Discord's own mentions of a role do. x86-64 and macOS.
      RoleColorMentions = "role-color-mentions",
      /// Role headers in the member list take their role's color. x86-64 and macOS.
      RoleColorMemberList = "role-color-member-list",
      /// People in a server's voice channels take their role color in the channel list. x86-64
      /// and macOS.
      RoleColorVoiceUsers = "role-color-voice-users",
      /// People in the dialog of who reacted take their role color. x86-64 and macOS.
      RoleColorReactors = "role-color-reactors",
      /// People in the dialog of who voted in a poll take their role color. x86-64 and macOS.
      RoleColorPollVoters = "role-color-poll-voters",
      /// In a message box Enter starts a new line and Ctrl+Enter (Command+Enter on macOS)
      /// sends. x86-64 and macOS.
      CtrlEnterSend = "ctrl-enter-send",
      /// A GIF chosen in the picker goes into the message box as its link instead of being
      /// sent. Desktop.
      GifPaste = "gif-paste",
      /// A collapsed server folder shows the folder glyph an open one shows, in the folder's
      /// colour, in place of its servers' icons, and without its mention and voice badges.
      /// Desktop.
      PlainFolderIcons = "plain-folder-icons",
      /// Selecting a server outside every folder, or Home or a DM, closes every server folder.
      /// Desktop.
      FolderCloseOutside = "folder-close-outside",
      /// Pressing Home closes every server folder. Desktop.
      FolderCloseHome = "folder-close-home",
      /// Opening a server folder closes the others. Desktop.
      FolderCloseOthers = "folder-close-others",
      /// Selecting a server in an open folder closes that folder. Desktop.
      FolderCloseSelected = "folder-close-selected",
      /// Selecting a server in a closed folder, as switching channels does, opens that folder.
      /// Desktop.
      FolderForceOpen = "folder-force-open",
   }
}

/// Where the servers of the row of [`horizontal_servers`] sit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RowAlign {
   /// Where the row begins: its left end, or its right one when reversed.
   #[default]
   Start,
   Center,
   End,
}

/// The `tweaks.take` name of [`Tweak::HorizontalServers`] at the window's
/// `bottom` or top, its servers placed by `align`, Home first from the left or
/// from the right with `reverse`. The last one taken wins.
#[must_use]
pub fn horizontal_servers(bottom: bool, align: RowAlign, reverse: bool) -> String {
   let mut name = Tweak::HorizontalServers.name().to_owned();
   if bottom {
      name.push_str(":bottom");
   }
   match align {
      RowAlign::Start => {},
      RowAlign::Center => name.push_str(":center"),
      RowAlign::End => name.push_str(":end"),
   }
   if reverse {
      name.push_str(":reverse");
   }
   name
}

/// The `tweaks.take` name that shows `count` quick reactions (1 to 20) in
/// Desktop's message hover bar in place of 3.
#[must_use]
pub fn quick_reactions(count: u8) -> String {
   format!("quick-reactions-{count}")
}

/// The `tweaks.take` name that plays Discord's own sounds (notifications,
/// calls, mutes, not voice or video) at `percent` (0 to 100) of their volume
/// on Desktop. The lowest any plugin holds wins.
#[must_use]
pub fn sound_volume(percent: u8) -> String {
   format!("sound-volume-{percent}")
}

/// Preferences for the next stream. The host validates the codec names.
#[must_use]
pub fn stream_codecs(video: &str, fallback: &str, audio: &str, force: bool) -> String {
   format!("stream-codecs:{video}:{fallback}:{audio}:{force}")
}

/// The `tweaks.take` name that sets Discord's go-idle timeout on Windows.
///
/// Discord goes idle after `minutes` without input, or never for 0. It goes
/// idle after 10 minutes on its own and this only puts that off, so 1 to 9 are
/// refused. The longest any plugin holds wins, with 0 longest.
#[must_use]
pub fn idle_timeout(minutes: u16) -> String {
   format!("idle-timeout-{minutes}")
}

names! {
   /// API endpoints the host matches by name, for `discord.endpoint.named`.
   Api {
      /// `/channels/{channel}/messages`
      Messages = "messages",
      /// `/channels/{channel}/messages/{message}`
      Message = "message",
      /// `/channels/{channel}/messages/search` and `/guilds/{guild}/messages/search`, read with
      /// `GET`, and the `POST` `search/tabs` under those and `/users/@me/messages`.
      Search = "search",
      /// `/channels/{channel}/pins` and `/channels/{channel}/messages/pins`
      Pins = "pins",
      /// `/channels/{channel}/attachments`
      Attachments = "attachments",
      /// `/channels/{channel}/typing`
      Typing = "typing",
      /// `/users/{user}/profile`
      Profile = "profile",
      /// `/users/{user}/badges`
      Badges = "badges",
      /// `/users/@me/relationships`
      Relationships = "relationships",
      /// `/channels/{channel}/messages/{message}/reactions/{emoji}/@me`
      Reaction = "reaction",
   }
}

names! {
   /// Discord's own rows in its context menus, which `ui.action.place` puts a row next to.
   MenuRow {
      /// Whichever row the message menu, or on phones a channel's, starts with. Phones take a row
      /// only `before` it.
      First = "first",
      /// Mark As Read, on people, channels and group DMs.
      MarkRead = "mark-read",
      /// Mute or Unmute, on a channel, category, group DM or server.
      Mute = "mute",
      /// A server's Privacy Settings.
      Privacy = "privacy",
      /// A server member's Roles.
      Roles = "roles",
      CloseDm = "close-dm",
      LeaveGroup = "leave-group",
      /// A message's Copy Text.
      CopyText = "copy-text",
      /// A message's Copy Message Link.
      CopyLink = "copy-link",
      /// A message's Delete Message.
      Delete = "delete",
   }
}

names! {
   /// Places `ui.mount` puts a node, by name.
   Slot {
      ComposerActions = "composer-actions",
      /// The account row at the foot of the channel list, ahead of Mute, on Desktop.
      AccountActions = "account-actions",
      HeaderActions = "header-actions",
      ServerList = "server-list",
      GifPicker = "gif-picker",
      SettingsPage = "settings-page",
   }
}

names! {
   /// Places `ui.decorate` draws, by name.
   Decoration {
      /// A line under a message's content. The id is the message's.
      MessageContent = "message-content",
      /// A line under a message's content, its text taken as Discord markup (mentions,
      /// emojis, timestamps and markdown) in the message's server and channel. Desktop draws it
      /// like a message, and phones as plain text with names. Hosts from before it refuse it as
      /// `not-found-in-this-build`.
      MessageContentMarkup = "message-content-markup",
      /// After a message's timestamp, on phones. Desktop draws it under the content.
      MessageHeader = "message-header",
      /// A small mark on a message, like an icon that tells its state. Desktop draws it after
      /// the author's name, and on a message that shows no name beside its text while the
      /// pointer is over the message, so it takes no line: three icons fit there, and any past
      /// them are left out. Where a row cannot tell the pointer is over it, as on arm64, such a
      /// message's mark takes a line under the content instead.
      /// Phones draw it after the timestamp, and on a message that shows none beside its text.
      /// The id is the message's. Hosts from before it refuse it as `not-found-in-this-build`.
      MessageMark = "message-mark",
      /// The tooltip of the icon on a timed out author, on Desktop. The id is the message's, and
      /// the pieces' text replaces Discord's. Hosts from before it refuse it as
      /// `not-found-in-this-build`.
      TimeoutTooltip = "timeout-tooltip",
      /// A message's body text, on Desktop. The id is the message's. Pieces are not drawn: the
      /// tint mixes into the text's own color with its alpha as the share, and the author's name
      /// keeps its color. Up to two color-only pieces supply further gradient stops, each
      /// mixed by its own alpha.
      MessageText = "message-text",
      /// After a name in the member and DM lists, and after the display name on phone
      /// profiles. The id is the user's.
      MemberName = "member-name",
      /// After the author's name in message headers. The id is the user's.
      AuthorName = "author-name",
      /// Before a channel's name in the channel list, on Desktop. The id is the channel's.
      ChannelStart = "channel-start",
      /// At the channel row's end, on Desktop.
      ChannelEnd = "channel-end",
      /// A row at the bottom of a server's tooltip, on Desktop. The id is the server's.
      ServerTooltip = "server-tooltip",
      /// Above a message's content, on Desktop. The id is the message's, and each piece's text is
      /// an earlier version, oldest first, drawn dimmed in the message's type with Discord's
      /// "(edited)" after it. Hosts from before it refuse it as `not-found-in-this-build`.
      MessageEdits = "message-edits",
      /// A message's row, on Desktop. The id is the message's. Pieces are not drawn: the tint
      /// washes the row's background, its alpha the strength. Hosts from before it refuse it as
      /// `not-found-in-this-build`.
      MessageRow = "message-row",
      /// The toolbar over a hovered message, on Desktop. The id is the message's. Pieces are not
      /// drawn: answering at all hides Discord's own buttons there, like for a message that is
      /// gone, and leaves those of `ui.add_message_button`. Hosts from before it refuse it as
      /// `not-found-in-this-build`.
      MessageToolbar = "message-toolbar",
      /// A message's pictures, videos, stickers and emoji, on Desktop. The id is the message's.
      /// Pieces are not drawn: answering at all draws them in gray, each in color while the
      /// pointer is on it. Hosts from before it refuse it as `not-found-in-this-build`.
      MessageMedia = "message-media",
      /// The character count under the message box, on Desktop x86-64. The id is
      /// `limit << 32 | length`, in characters. While a plugin decorates it, the count shows
      /// for any text within the limit, and the first piece's text (up to 19 bytes) stands in
      /// for the characters left. Over the limit Discord's own count stays. Hosts from before it
      /// refuse it as `not-found-in-this-build`.
      ComposerCount = "composer-count",
   }
}

names! {
   /// Switches in the account's settings by their dotted keys, for
   /// `discord-write.set-account-switch`.
   ///
   /// These are the 48 that Discord 2.0.101321 writes as switches. Any other switch key the
   /// running build has works too.
   AccountSwitch {
      AlwaysDeliver = "ads.always_deliver",
      DarkSidebar = "appearance.dark_sidebar",
      DeveloperMode = "appearance.developer_mode",
      AllowVoiceRecording = "clips.allow_voice_recording",
      RtcPanelShowVoiceStates = "debug.rtc_panel_show_voice_states",
      ViewedTutorial = "inbox.viewed_tutorial",
      CustomStatusPushNotifications = "notifications.custom_status_push_notifications",
      EnableBurstReactionNotifications = "notifications.enable_burst_reaction_notifications",
      EnableFriendAnniversaryNotifications = "notifications.enable_friend_anniversary_notifications",
      EnableFriendGamingActivityNotifications = "notifications.enable_friend_gaming_activity_notifications",
      EnableFriendOnlineNotifications = "notifications.enable_friend_online_notifications",
      EnableProfileUpdatesNotifications = "notifications.enable_profile_updates_notifications",
      EnableScreenDowntimeScheduleNotifications = "notifications.enable_screen_downtime_schedule_notifications",
      EnableSummaryReminderNotifications = "notifications.enable_summary_reminder_notifications",
      EnableUpcomingServerEventNotifications = "notifications.enable_upcoming_server_event_notifications",
      EnableVoiceActivityNotifications = "notifications.enable_voice_activity_notifications",
      NotifyFriendsOnComeOnline = "notifications.notify_friends_on_come_online",
      NotifyFriendsOnCustomStatusUpdate = "notifications.notify_friends_on_custom_status_update",
      NotifyFriendsOnGoLive = "notifications.notify_friends_on_go_live",
      NotifyFriendsOnProfileUpdate = "notifications.notify_friends_on_profile_update",
      NotifyServerMembersOnGoLive = "notifications.notify_server_members_on_go_live",
      AllowActivityPartyPrivacyFriends = "privacy.allow_activity_party_privacy_friends",
      AllowActivityPartyPrivacyVoiceChannel = "privacy.allow_activity_party_privacy_voice_channel",
      DetectPlatformAccounts = "privacy.detect_platform_accounts",
      FamilyCenterEnabledV2 = "privacy.family_center_enabled_v2",
      ShowCurrentGame = "status.show_current_game",
      AnimateEmoji = "text_and_images.animate_emoji",
      ConvertEmoticons = "text_and_images.convert_emoticons",
      DisplayCompactAvatars = "text_and_images.display_compact_avatars",
      EnableTtsCommand = "text_and_images.enable_tts_command",
      GifAutoPlay = "text_and_images.gif_auto_play",
      IncludeGameMentionsInAutocomplete = "text_and_images.include_game_mentions_in_autocomplete",
      IncludeStickersInAutocomplete = "text_and_images.include_stickers_in_autocomplete",
      InlineAttachmentMedia = "text_and_images.inline_attachment_media",
      InlineEmbedMedia = "text_and_images.inline_embed_media",
      IsCrossDmSearchEnabled = "text_and_images.is_cross_dm_search_enabled",
      MessageDisplayCompact = "text_and_images.message_display_compact",
      RenderEmbeds = "text_and_images.render_embeds",
      RenderReactions = "text_and_images.render_reactions",
      ShowCommandSuggestions = "text_and_images.show_command_suggestions",
      UseLegacyChatInput = "text_and_images.use_legacy_chat_input",
      UseRichChatInput = "text_and_images.use_rich_chat_input",
      UseThreadSidebar = "text_and_images.use_thread_sidebar",
      ViewImageDescriptions = "text_and_images.view_image_descriptions",
      AlwaysPreviewVideo = "voice_and_video.always_preview_video",
      DisableStreamPreviews = "voice_and_video.disable_stream_previews",
      NativePhoneIntegrationEnabled = "voice_and_video.native_phone_integration_enabled",
      StreamNotificationsEnabled = "voice_and_video.stream_notifications_enabled",
   }
}

/// The query that reads the account's settings out of the cache, for
/// [`UserSettings`].
pub const USER_SETTINGS: &str = "SELECT v FROM user_settings_proto WHERE k = 'settings.preloaded'";

/// The account's `PreloadedUserSettings` protobuf, as the cache keeps it.
/// A field the protobuf leaves out reads as `None`.
pub struct UserSettings<'a>(&'a [u8]);

impl<'a> UserSettings<'a> {
   #[must_use]
   pub const fn new(proto: &'a [u8]) -> Self {
      Self(proto)
   }

   /// `localization.locale`, like `en-US`.
   #[must_use]
   pub fn locale(&self) -> Option<&'a str> {
      let value = message(self.0, 12).and_then(|localization| message(localization, 1))?;
      str::from_utf8(message(value, 1)?).ok()
   }

   /// `status.show_current_game`, which Discord takes as on when unset.
   #[must_use]
   pub fn shows_current_game(&self) -> Option<bool> {
      self.wrapped_bool(11, 3)
   }

   fn wrapped_bool(&self, section: u64, key: u64) -> Option<bool> {
      let value = message(message(self.0, section)?, key)?;
      Some(
         fields(value)
            .any(|(number, field)| number == 1 && matches!(field, Field::Varint(on) if on != 0)),
      )
   }

   /// `voice_and_video.disable_stream_previews`, which Discord takes as off
   /// when unset.
   #[must_use]
   pub fn disables_stream_previews(&self) -> bool {
      self.wrapped_bool(5, 10).unwrap_or(false)
   }
}

enum Field<'a> {
   Varint(u64),
   Bytes(&'a [u8]),
   Fixed,
}

/// The last length-delimited field `number` of `proto`, the one a reader
/// keeps.
fn message(proto: &[u8], number: u64) -> Option<&[u8]> {
   fields(proto)
      .filter_map(|(at, field)| {
         match field {
            Field::Bytes(bytes) if at == number => Some(bytes),
            _ => None,
         }
      })
      .last()
}

/// Each field of `proto` in order, stopping at the first that does not
/// decode.
fn fields(mut proto: &[u8]) -> impl Iterator<Item = (u64, Field<'_>)> {
   std::iter::from_fn(move || {
      let key = varint(&mut proto)?;
      let field = match key & 7 {
         0 => Field::Varint(varint(&mut proto)?),
         1 | 5 => {
            let width = if key & 7 == 1 { 8 } else { 4 };
            proto = proto.get(width..)?;
            Field::Fixed
         },
         2 => {
            let len = usize::try_from(varint(&mut proto)?).ok()?;
            let (bytes, rest) = proto.split_at_checked(len)?;
            proto = rest;
            Field::Bytes(bytes)
         },
         _ => return None,
      };
      Some((key >> 3, field))
   })
}

fn varint(proto: &mut &[u8]) -> Option<u64> {
   let mut value = 0u64;
   for shift in (0..64).step_by(7) {
      let (&byte, rest) = proto.split_first()?;
      *proto = rest;
      value |= u64::from(byte & 0x7F) << shift;
      if byte < 0x80 {
         return Some(value);
      }
   }
   None
}
