use std::collections::{BTreeMap, VecDeque};

use streammind_events::StreamEvent;

/// Mensajes que se recuerdan como mucho. Mantiene baratas y rápidas las respuestas.
const MAX_MESSAGES: usize = 30;

/// Lo que el bot recuerda de la conversación en curso. Vive solo en memoria.
#[derive(Default)]
pub struct Context {
    messages: VecDeque<StreamEvent>,
    /// La información del stream nunca se desaloja
    stream_info: BTreeMap<String, String>,
    max_tokens: usize,
}

impl Context {
    pub fn new(max_tokens: usize) -> Self {
        Self {
            max_tokens,
            ..Default::default()
        }
    }

    pub fn push(&mut self, event: StreamEvent) {
        match event {
            StreamEvent::StreamInfo { key, value } => {
                self.stream_info.insert(key, value);
            }
            StreamEvent::Shutdown => return,
            message => self.messages.push_back(message),
        }
        // Se deja siempre el último mensaje, aunque sea enorme. La mitad del
        // contexto queda libre para la personalidad y la respuesta.
        while self.messages.len() > 1
            && (self.messages.len() > MAX_MESSAGES || self.tokens() > self.max_tokens / 2)
        {
            self.messages.pop_front();
        }
    }

    pub fn messages(&self) -> Vec<StreamEvent> {
        self.messages.iter().cloned().collect()
    }

    pub fn stream_info(&self) -> &BTreeMap<String, String> {
        &self.stream_info
    }

    /// Estimación: unos tres caracteres por token en español.
    pub fn tokens(&self) -> usize {
        let messages = self.messages.iter().map(|e| match e {
            StreamEvent::ChatMessage {
                user_name, content, ..
            } => user_name.len() + content.len(),
            StreamEvent::StreamerVoice { content, .. } => content.len(),
            StreamEvent::BotMessage {
                bot_name, content, ..
            } => bot_name.len() + content.len(),
            StreamEvent::StreamInfo { .. } | StreamEvent::Shutdown => 0,
        });
        let info = self.stream_info.iter().map(|(k, v)| k.len() + v.len());
        messages.chain(info).sum::<usize>().div_ceil(3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voice(content: &str) -> StreamEvent {
        StreamEvent::StreamerVoice {
            content: content.to_string(),
            timestamp: Default::default(),
        }
    }

    #[test]
    fn olvida_lo_mas_antiguo_pero_no_la_informacion_del_stream() {
        let mut context = Context::new(4096);
        context.push(StreamEvent::StreamInfo {
            key: "tema".into(),
            value: "Rust".into(),
        });
        for i in 0..40 {
            context.push(voice(&i.to_string()));
        }
        assert_eq!(context.messages().len(), MAX_MESSAGES);
        assert_eq!(context.messages()[0], voice("10"));
        assert_eq!(context.stream_info()["tema"], "Rust");
    }

    #[test]
    fn respeta_el_limite_de_tokens() {
        let mut context = Context::new(100);
        for _ in 0..5 {
            context.push(voice(&"a".repeat(60)));
        }
        assert_eq!(context.messages().len(), 2);
        assert!(context.tokens() <= 50);
    }
}
