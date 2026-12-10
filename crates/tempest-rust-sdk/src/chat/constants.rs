//! Enums the chat tables and schemas share: the port of
//! `tempest_fastapi_sdk.chat.constants`.
//!
//! The columns store each member's value as text, so a row read back is
//! compared through [`from_value`](ConversationKindEnum::from_value).

use std::fmt;

use serde::{Serialize, Serializer};
use serde_json::Value;

use crate::schemas::Loc;
use crate::schemas::input::{FromInput, InputErrors, enum_member};

macro_rules! chat_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident => $value:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$variant_meta])* $variant),+
        }

        impl $name {
            /// Every member, in declaration order.
            pub const MEMBERS: &'static [Self] = &[$(Self::$variant),+];

            /// The member's value, as the column stores it.
            #[must_use]
            pub const fn value(self) -> &'static str {
                match self {
                    $(Self::$variant => $value),+
                }
            }

            /// The member whose value is exactly `value`.
            #[must_use]
            pub fn from_value(value: &str) -> Option<Self> {
                Self::MEMBERS.iter().copied().find(|member| member.value() == value)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str(self.value())
            }
        }

        impl Serialize for $name {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.value())
            }
        }

        impl FromInput for $name {
            /// Pydantic's enum validation: the exact value, or an `enum`
            /// error listing every value.
            fn from_input(input: &Value, loc: &[Loc], errors: &mut InputErrors) -> Option<Self> {
                let choices: Vec<(&str, Self)> =
                    Self::MEMBERS.iter().map(|member| (member.value(), *member)).collect();
                enum_member(input, &choices, loc, errors)
            }
        }
    };
}

chat_enum! {
    /// Whether a conversation is a private pair or a named group:
    /// `ConversationKindEnum`.
    ConversationKindEnum {
        /// `direct`: exactly two people; opening it again returns the
        /// existing thread.
        Direct => "direct",
        /// `group`: any number of people, with roles and a title.
        Group => "group",
    }
}

chat_enum! {
    /// What a participant may do inside a conversation:
    /// `ParticipantRoleEnum`.
    ParticipantRoleEnum {
        /// `member`: reads and posts.
        Member => "member",
        /// `admin`: also adds and removes members and edits the group.
        Admin => "admin",
        /// `owner`: also changes the role of an admin; cannot be removed.
        Owner => "owner",
    }
}

chat_enum! {
    /// What a message carries: `MessageKindEnum`.
    MessageKindEnum {
        /// `text`: a body only.
        Text => "text",
        /// `image`: a picture, with an optional caption.
        Image => "image",
        /// `video`: a video, with an optional caption.
        Video => "video",
        /// `audio`: an audio file.
        Audio => "audio",
        /// `voice`: a recorded voice note, with its waveform.
        Voice => "voice",
        /// `document`: any other file.
        Document => "document",
        /// `location`: a point, in the payload.
        Location => "location",
        /// `contact`: a contact card, in the payload.
        Contact => "contact",
        /// `system`: an event the service wrote, a [`SystemEventEnum`].
        System => "system",
    }
}

chat_enum! {
    /// The structured event behind a [`MessageKindEnum::System`] message:
    /// `SystemEventEnum`.
    SystemEventEnum {
        /// `conversation_created`: a group was opened.
        ConversationCreated => "conversation_created",
        /// `participants_added`: people joined a group.
        ParticipantsAdded => "participants_added",
        /// `participant_removed`: an admin removed someone.
        ParticipantRemoved => "participant_removed",
        /// `participant_left`: someone left.
        ParticipantLeft => "participant_left",
        /// `title_changed`: the group was renamed.
        TitleChanged => "title_changed",
        /// `description_changed`: the group's subject changed.
        DescriptionChanged => "description_changed",
        /// `role_changed`: a participant's role changed.
        RoleChanged => "role_changed",
    }
}
