use std::{future::Future, pin::Pin};

pub type SpeechFuture = Pin<Box<dyn Future<Output = Result<(), anyhow::Error>> + Send>>;

/// Quien dice las respuestas en voz alta.
pub trait Speaker: Send + Sync + 'static {
    /// Termina cuando acaba de sonar. Si se cancela, el bot se calla.
    fn speak(&self, text: String, voice: Option<String>) -> SpeechFuture;
}

/// Lo que se lee en voz alta: el código se queda solo en pantalla.
pub fn spoken(text: &str) -> String {
    // Los trozos impares están entre ```. Si falta el cierre, el resto es código
    let (mut speech, mut code) = (String::new(), false);
    for part in text.split("```") {
        if !code {
            speech.push_str(part);
            speech.push(' ');
        }
        code = !code;
    }
    let speech = speech.replace(['`', '*', '#'], "");
    let speech = speech.split_whitespace().collect::<Vec<_>>().join(" ");
    if speech.is_empty() && text.contains("```") {
        "Te dejo el código en pantalla.".to_string()
    } else {
        speech
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn el_codigo_no_se_lee() {
        for (text, speech) in [
            ("Hola, ¿qué tal?", "Hola, ¿qué tal?"),
            (
                "Claro:\n```rust\nfn main() {}\n```\nListo.",
                "Claro: Listo.",
            ),
            ("Claro:\n```rust\nfn main() {", "Claro:"),
            ("```\nls\n```", "Te dejo el código en pantalla."),
            ("Usa `ls` **ya**", "Usa ls ya"),
        ] {
            assert_eq!(spoken(text), speech);
        }
    }
}
