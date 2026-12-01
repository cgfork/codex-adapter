use std::{error::Error, fmt, time::Duration};

use codebridge_core::{AgentOutput, Bot as CoreBot, BotEvent, BridgeResult};
use codexbridge::parse_jsonl;
use teloxide::{
    Bot, RequestError,
    payloads::{GetUpdatesSetters, SendDocumentSetters, SendMessageSetters},
    requests::Requester,
    types::{
        AllowedUpdate, ChatId, InlineKeyboardButton, InlineKeyboardMarkup, InputFile,
        MessageEntity, MessageEntityKind, MessageId, ParseMode, UpdateKind, UserId,
    },
    utils::command::BotCommands,
};
use tokio::{sync::mpsc::Sender, time::sleep};

use crate::{
    ApprovalSignal, Command, DEFAULT_COLLAPSE_LINES, IncomingMessage, OutgoingMessage,
    render::render_output_with_collapse_lines,
    text::{MAX_TEXT_LENGTH, RenderedText},
};

#[derive(Clone)]
pub struct TelegramBot {
    bot: Bot,
    collapse_lines: usize,
}

pub struct TelegramTransportError {
    operation: &'static str,
    source: RequestError,
}

impl TelegramTransportError {
    fn new(operation: &'static str, source: RequestError) -> Self {
        Self { operation, source }
    }
}

impl fmt::Display for TelegramTransportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.operation)
    }
}

impl fmt::Debug for TelegramTransportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TelegramTransportError")
            .field("operation", &self.operation)
            .finish_non_exhaustive()
    }
}

impl Error for TelegramTransportError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(&self.source)
    }
}

impl TelegramBot {
    pub fn new(bot: Bot) -> Self {
        Self {
            bot,
            collapse_lines: DEFAULT_COLLAPSE_LINES,
        }
    }

    /// Collapse messages longer than this many lines. A value of zero disables collapsing.
    pub fn with_collapse_lines(mut self, collapse_lines: usize) -> Self {
        self.collapse_lines = collapse_lines;
        self
    }

    fn plain_message(&self, chat_id: ChatId, text: String) -> <Bot as Requester>::SendMessage {
        let entity = collapse_plain_text(&text, self.collapse_lines);
        let request = self.bot.send_message(chat_id, text);
        match entity {
            Some(entity) => request.entities([entity]),
            None => request,
        }
    }
}

impl CoreBot for TelegramBot {
    type ChatId = ChatId;
    type UserId = UserId;
    type MessageId = MessageId;

    async fn run(&self, events: Sender<BotEvent<Self>>) -> BridgeResult<()> {
        poll_updates(self.bot.clone(), events, IncomingMessage::into_core)
            .await
            .map_err(|error| TelegramTransportError::new("Telegram polling failed", error))?;
        Ok(())
    }

    async fn send(&self, chat_id: &ChatId, output: &[AgentOutput]) -> BridgeResult<()> {
        send_entries(
            &self.bot,
            *chat_id,
            render_output_with_collapse_lines(output, self.collapse_lines),
        )
        .await
        .map_err(|error| {
            TelegramTransportError::new("Telegram output delivery failed", error).into()
        })
    }

    async fn send_notice(&self, chat_id: &ChatId, text: &str) -> BridgeResult<()> {
        if text.is_empty() {
            return Ok(());
        }
        let delivery = if fits_text_message(text) {
            self.plain_message(*chat_id, text.to_owned()).await
        } else {
            self.bot
                .send_document(*chat_id, text_attachment("notice.txt", text.to_owned()))
                .await
        };
        delivery.map_err(|error| {
            TelegramTransportError::new("Telegram notice delivery failed", error)
        })?;
        Ok(())
    }

    async fn request_approval(&self, chat_id: &ChatId, text: &str) -> BridgeResult<MessageId> {
        let keyboard = InlineKeyboardMarkup::new([[
            InlineKeyboardButton::callback("Allow", ApprovalSignal::Allow.callback_data()),
            InlineKeyboardButton::callback("Deny", ApprovalSignal::Deny.callback_data()),
        ]]);
        let delivery = if fits_text_message(text) {
            self.plain_message(*chat_id, text.to_owned())
                .reply_markup(keyboard)
                .await
        } else {
            self.bot
                .send_document(*chat_id, text_attachment("approval.txt", text.to_owned()))
                .caption("Approval request")
                .reply_markup(keyboard)
                .await
        };
        Ok(delivery
            .map_err(|error| {
                TelegramTransportError::new("Telegram approval delivery failed", error)
            })?
            .id)
    }

    async fn clear_approval(&self, chat_id: &ChatId, message_id: &MessageId) -> BridgeResult<()> {
        self.bot
            .edit_message_reply_markup(*chat_id, *message_id)
            .await
            .map_err(|error| {
                TelegramTransportError::new("Telegram approval cleanup failed", error)
            })?;
        Ok(())
    }
}

pub async fn run(bot: Bot, events: Sender<IncomingMessage>) -> Result<(), RequestError> {
    tokio::select! {
        result = poll_updates(bot, events, Some) => result,
        _ = tokio::signal::ctrl_c() => Ok(()),
    }
}

async fn poll_updates<T, F>(bot: Bot, events: Sender<T>, normalize: F) -> Result<(), RequestError>
where
    T: Send,
    F: Fn(IncomingMessage) -> Option<T>,
{
    tracing::info!("Initializing Telegram bot");
    let me = bot.get_me().await?;
    bot.set_my_commands(Command::bot_commands()).await?;
    match bot.get_webhook_info().await {
        Ok(info) if info.url.is_some() => {
            if bot.delete_webhook().await.is_err() {
                tracing::warn!("Could not remove Telegram webhook before polling");
            }
        }
        Err(_) => tracing::warn!("Could not inspect Telegram webhook before polling"),
        _ => {}
    }
    let username = me.username().to_owned();
    tracing::info!("Starting Telegram update polling");

    let mut offset = 0;
    let mut consecutive_failures = 0_u32;
    loop {
        if events.is_closed() {
            break;
        }
        let updates = match bot
            .get_updates()
            .offset(offset)
            .timeout(10)
            .allowed_updates(vec![AllowedUpdate::Message, AllowedUpdate::CallbackQuery])
            .await
        {
            Ok(updates) => {
                consecutive_failures = 0;
                updates
            }
            Err(error) => {
                consecutive_failures = consecutive_failures.saturating_add(1);
                tracing::warn!(
                    consecutive_failures,
                    "Telegram polling request failed; retrying"
                );
                sleep(polling_retry_delay(&error, consecutive_failures)).await;
                continue;
            }
        };
        for update in updates {
            offset = offset.max(next_offset(update.id.0));
            let incoming = match update.kind {
                UpdateKind::Message(message) => {
                    Some(IncomingMessage::from_message(message, &username))
                }
                UpdateKind::CallbackQuery(query) => {
                    if bot.answer_callback_query(query.id.clone()).await.is_err() {
                        tracing::warn!("Could not acknowledge Telegram callback");
                    }
                    IncomingMessage::from_callback_query(query)
                }
                _ => None,
            };
            if let Some(event) = incoming.and_then(&normalize) {
                if events.send(event).await.is_err() {
                    tracing::info!("Telegram event receiver closed");
                    return Ok(());
                }
            }
        }
    }
    tracing::info!("Telegram update polling stopped");
    Ok(())
}

fn next_offset(id: u32) -> i32 {
    i32::try_from(id).unwrap_or(i32::MAX - 1).saturating_add(1)
}

fn polling_retry_delay(error: &RequestError, consecutive_failures: u32) -> Duration {
    match error {
        RequestError::RetryAfter(seconds) => seconds.duration(),
        _ => Duration::from_secs(2_u64.pow(consecutive_failures.min(4))),
    }
}

pub async fn send(
    bot: &Bot,
    message: &OutgoingMessage,
) -> Result<(), Box<dyn Error + Send + Sync>> {
    let output = parse_jsonl(&message.stdout)?;
    send_entries(
        bot,
        message.chat_id,
        render_output_with_collapse_lines(&output, DEFAULT_COLLAPSE_LINES),
    )
    .await?;
    Ok(())
}

async fn send_entries(
    bot: &Bot,
    chat_id: ChatId,
    entries: impl Iterator<Item = RenderedText>,
) -> Result<(), RequestError> {
    for RenderedText { html, text } in entries {
        if !fits_text_message(&text) {
            let message = bot
                .send_document(chat_id, text_attachment("output.txt", text))
                .await?;
            tracing::debug!(
                message_id = message.id.0,
                "Telegram acknowledged output attachment"
            );
            continue;
        }
        let requested_expandable_quote = html.starts_with("<blockquote expandable>");
        let message = bot
            .send_message(chat_id, html)
            .parse_mode(ParseMode::Html)
            .await?;
        tracing::debug!(
            message_id = message.id.0,
            requested_expandable_quote,
            received_expandable_quote = message.entities().is_some_and(|entities| {
                entities
                    .iter()
                    .any(|entity| entity.kind == MessageEntityKind::ExpandableBlockquote)
            }),
            "Telegram acknowledged agent output"
        );
    }
    Ok(())
}

fn collapse_plain_text(text: &str, collapse_lines: usize) -> Option<MessageEntity> {
    (collapse_lines != 0 && text.trim_end().lines().nth(collapse_lines).is_some()).then(|| {
        MessageEntity::new(
            MessageEntityKind::ExpandableBlockquote,
            0,
            text.encode_utf16().count(),
        )
    })
}

fn fits_text_message(text: &str) -> bool {
    text.trim().encode_utf16().nth(MAX_TEXT_LENGTH).is_none()
}

fn text_attachment(file_name: &'static str, text: String) -> InputFile {
    InputFile::memory(text.into_bytes()).file_name(file_name)
}

#[cfg(test)]
mod tests {
    use std::{error::Error as _, time::Duration};

    use teloxide::{
        RequestError,
        types::{MessageEntityKind, Seconds},
    };

    use super::{
        TelegramTransportError, collapse_plain_text, fits_text_message, next_offset,
        polling_retry_delay,
    };

    #[test]
    fn checks_telegram_text_limit_in_utf16_units() {
        let text = "😀".repeat(2048);
        assert!(fits_text_message(&text));
        assert!(fits_text_message(&format!("{text}\n\n")));
        assert!(!fits_text_message(&format!("{text}x")));
    }

    #[test]
    fn collapses_plain_text_with_a_utf16_entity() {
        let five_lines = "one\r\ntwo\r\n<&&>\r\nfour\r\n😀";
        assert!(collapse_plain_text(&format!("{five_lines}\r\n\r\n"), 5).is_none());

        let six_lines = format!("{five_lines}\r\nsix \r\n");
        let entity = collapse_plain_text(&six_lines, 5).unwrap();
        assert_eq!(entity.kind, MessageEntityKind::ExpandableBlockquote);
        assert_eq!(entity.offset, 0);
        assert_eq!(entity.length, six_lines.encode_utf16().count());
        assert!(collapse_plain_text(&six_lines, 0).is_none());
    }

    #[test]
    fn update_offset_advances_past_received_updates() {
        assert_eq!(next_offset(41), 42);
        assert_eq!(next_offset(i32::MAX as u32), i32::MAX);
    }

    #[test]
    fn transport_error_hides_sensitive_response_but_preserves_source() {
        let source = RequestError::InvalidJson {
            source: serde_json::from_str::<serde_json::Value>("{")
                .unwrap_err()
                .into(),
            raw: "bot-token-secret".into(),
        };
        let error = TelegramTransportError::new("Telegram polling failed", source);
        assert_eq!(error.to_string(), "Telegram polling failed");
        assert!(!format!("{error:?}").contains("bot-token-secret"));
        let source = error
            .source()
            .unwrap()
            .downcast_ref::<RequestError>()
            .unwrap();
        assert!(matches!(source, RequestError::InvalidJson { .. }));
    }

    #[test]
    fn polling_uses_telegram_retry_after_before_exponential_backoff() {
        let limit = RequestError::RetryAfter(Seconds::from_seconds(37));
        assert_eq!(polling_retry_delay(&limit, 1), Duration::from_secs(37));
        assert_eq!(polling_retry_delay(&limit, 10), Duration::from_secs(37));
        let other = RequestError::InvalidJson {
            source: serde_json::from_str::<serde_json::Value>("{")
                .unwrap_err()
                .into(),
            raw: "{}".into(),
        };
        assert_eq!(polling_retry_delay(&other, 1), Duration::from_secs(2));
        assert_eq!(polling_retry_delay(&other, 10), Duration::from_secs(16));
    }
}
