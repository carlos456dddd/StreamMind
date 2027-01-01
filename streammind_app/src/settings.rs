//! Lo que se configura en «Conexiones». Se guarda en el archivo `.env`, que Git ignora.

use std::{
    env, fs, io,
    path::{Path, PathBuf},
};

use anyhow::{Context, anyhow, bail};
use streammind_config::models::{config::AppConfig, model_con::ai::ClaudeWork};
use url::Url;

const CLAUDE_KEY: &str = "ANTHROPIC_API_KEY";
const DATABASE_URL: &str = "DATABASE_URL";
const USE_CLAUDE: &str = "STREAMMIND_USAR_CLAUDE";
const CLAUDE_MODEL: &str = "STREAMMIND_MODELO_CLAUDE";
const CLAUDE_FOR: &str = "STREAMMIND_CLAUDE_RESPONDE";
const MAX_USD: &str = "STREAMMIND_TOPE_USD";
const USE_LOCAL: &str = "STREAMMIND_USAR_OLLAMA";
const LOCAL_MODEL: &str = "STREAMMIND_MODELO_OLLAMA";
const USE_MYSQL: &str = "STREAMMIND_USAR_MYSQL";

pub const DEFAULT_OLLAMA: &str = "http://localhost:11434";

const WORKS: [(ClaudeWork, &str); 4] = [
    (ClaudeWork::Streamer, "streamer"),
    (ClaudeWork::Mentions, "mentions"),
    (ClaudeWork::Chat, "chat"),
    (ClaudeWork::Bots, "bots"),
];

// Sin Debug: lleva claves
#[derive(Clone, PartialEq)]
pub struct Settings {
    pub use_claude: bool,
    pub claude_key: String,
    pub claude_model: String,
    pub claude_for: Vec<ClaudeWork>,
    pub max_usd: f64,
    pub use_local: bool,
    pub ollama_host: String,
    /// Vacío: cada bot usa el suyo
    pub local_model: String,
    pub mysql: Mysql,
}

#[derive(Clone, PartialEq)]
pub struct Mysql {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub user: String,
    pub password: String,
    pub database: String,
}

impl Settings {
    /// Lo guardado en el entorno; lo que falte, de `default.toml`.
    pub fn load(config: &AppConfig) -> Self {
        let ai = &config.ai;
        let flag = |name, default| var(name).map_or(default, |v| v == "true");
        let url = var(DATABASE_URL);
        Self {
            use_claude: flag(USE_CLAUDE, ai.use_claude),
            claude_key: var(CLAUDE_KEY).unwrap_or_default(),
            claude_model: var(CLAUDE_MODEL).unwrap_or_else(|| ai.claude_model.clone()),
            claude_for: match env::var(CLAUDE_FOR) {
                Ok(list) => WORKS
                    .iter()
                    .filter(|(_, name)| list.split(',').any(|n| n.trim() == *name))
                    .map(|(work, _)| *work)
                    .collect(),
                Err(_) => ai.claude_for.clone(),
            },
            max_usd: var(MAX_USD)
                .and_then(|v| v.parse().ok())
                .filter(|v: &f64| v.is_finite() && *v >= 0.0)
                .unwrap_or(ai.max_session_usd),
            use_local: flag(USE_LOCAL, ai.use_local),
            // En default.toml, host es el nombre de una variable de entorno
            ollama_host: var(&config.ollama.host).unwrap_or_else(|| DEFAULT_OLLAMA.into()),
            local_model: var(LOCAL_MODEL).unwrap_or_default(),
            mysql: Mysql {
                enabled: flag(USE_MYSQL, url.is_some()),
                ..Mysql::parse(url.as_deref().unwrap_or_default())
            },
        }
    }

    /// Quita espacios que se cuelan al pegar y comprueba lo que se puede sin conexión.
    pub fn clean(&mut self) -> Result<(), anyhow::Error> {
        for text in [
            &mut self.claude_key,
            &mut self.ollama_host,
            &mut self.local_model,
            &mut self.mysql.host,
            &mut self.mysql.user,
            &mut self.mysql.database,
        ] {
            *text = text.trim().to_string();
        }
        if !self.claude_key.chars().all(|c| c.is_ascii_graphic()) {
            bail!("La clave de Claude tiene espacios o caracteres que no son válidos");
        }
        if self.ollama_host.is_empty() {
            self.ollama_host = DEFAULT_OLLAMA.into();
        } else if !self.ollama_host.contains("://") {
            self.ollama_host = format!("http://{}", self.ollama_host);
        }
        Url::parse(&self.ollama_host).context("La dirección de Ollama no es válida")?;
        if self.mysql.enabled {
            self.mysql.url()?;
        }
        Ok(())
    }

    pub fn save(&self, config: &AppConfig, path: &Path) -> Result<(), anyhow::Error> {
        let works: Vec<&str> = WORKS
            .iter()
            .filter(|(work, _)| self.claude_for.contains(work))
            .map(|(_, name)| *name)
            .collect();
        let mut values = vec![
            (CLAUDE_KEY, self.claude_key.clone()),
            (USE_CLAUDE, self.use_claude.to_string()),
            (CLAUDE_MODEL, self.claude_model.clone()),
            (CLAUDE_FOR, works.join(",")),
            (MAX_USD, self.max_usd.to_string()),
            (USE_LOCAL, self.use_local.to_string()),
            (&config.ollama.host, self.ollama_host.clone()),
            (LOCAL_MODEL, self.local_model.clone()),
            (USE_MYSQL, self.mysql.enabled.to_string()),
        ];
        // Si está apagado puede estar a medio rellenar: se conserva la que hubiera
        if let Ok(url) = self.mysql.url() {
            values.push((DATABASE_URL, url.to_string()));
        }
        write_env(path, &values).with_context(|| format!("no se pudo guardar {}", path.display()))
    }
}

impl Mysql {
    fn parse(text: &str) -> Self {
        let url = Url::parse(text).ok();
        let url = url.as_ref();
        let decode = |text: &str| {
            url::form_urlencoded::parse(format!("v={}", text.replace('+', "%2B")).as_bytes())
                .next()
                .map(|(_, value)| value.into_owned())
                .unwrap_or_default()
        };
        let or = |value: String, default: &str| {
            if value.is_empty() {
                default.to_string()
            } else {
                value
            }
        };
        Self {
            enabled: url.is_some(),
            host: or(
                url.and_then(Url::host_str).unwrap_or_default().into(),
                "localhost",
            ),
            port: url.and_then(Url::port).unwrap_or(3306),
            user: or(decode(url.map_or("", Url::username)), "root"),
            password: decode(url.and_then(Url::password).unwrap_or_default()),
            database: or(
                decode(url.map_or("", |u| u.path().trim_start_matches('/'))),
                "streammind",
            ),
        }
    }

    pub fn url(&self) -> Result<Url, anyhow::Error> {
        if self.host.is_empty() || self.user.is_empty() || self.database.is_empty() {
            bail!("Faltan datos de MySQL: servidor, usuario o base de datos");
        }
        let valid = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
        if !self.database.chars().all(valid) {
            bail!("El nombre de la base de datos solo puede llevar letras, números, _ y -");
        }
        let invalid = |_| anyhow!("Los datos de MySQL no son válidos");
        let mut url = Url::parse("mysql://localhost")?;
        url.set_host(Some(&self.host))
            .context("El servidor de MySQL no es válido")?;
        url.set_port(Some(self.port)).map_err(invalid)?;
        url.set_username(&self.user).map_err(invalid)?;
        // set_password deja pasar los % tal cual, y luego se leerían como otra cosa
        let password = self.password.replace('%', "%25");
        url.set_password(Some(&password).filter(|p| !p.is_empty()).map(|p| &**p))
            .map_err(invalid)?;
        url.set_path(&self.database);
        Ok(url)
    }
}

fn var(name: &str) -> Option<String> {
    env::var(name).ok().filter(|v| !v.trim().is_empty())
}

/// El `.env` del proyecto. No se busca en carpetas superiores: podría ser el de otro
/// programa. Se llama desde `streammind_config`.
pub fn env_file() -> PathBuf {
    let root = Path::new("../.env");
    let here = Path::new(".env");
    if !here.exists() && (root.exists() || Path::new("../Cargo.toml").exists()) {
        root.into()
    } else {
        here.into()
    }
}

/// Cambia esas variables y deja el resto del archivo como estaba.
fn write_env(path: &Path, values: &[(&str, String)]) -> io::Result<()> {
    let old = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(e) if e.kind() == io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e),
    };
    let name = |line: &str| {
        let line = line.trim_start();
        let line = line.strip_prefix("export ").unwrap_or(line);
        line.split_once('=')
            .map(|(name, _)| name.trim().to_string())
    };
    let mut new: String = old
        .lines()
        .filter(|line| name(line).is_none_or(|n| !values.iter().any(|(key, _)| *key == n)))
        .flat_map(|line| [line, "\n"])
        .collect();
    for (key, value) in values {
        new.push_str(&format!("{key}={}\n", quote(value)));
    }
    // Primero a un archivo aparte: si algo falla a medias, no se pierde el anterior
    let temporary = path.with_extension("env.tmp");
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    io::Write::write_all(&mut options.open(&temporary)?, new.as_bytes())?;
    fs::rename(&temporary, path)
}

fn quote(value: &str) -> String {
    let mut quoted = String::from("\"");
    for c in value.chars() {
        if matches!(c, '\\' | '"' | '$') {
            quoted.push('\\');
        }
        quoted.push(c);
    }
    quoted.push('"');
    quoted
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guardar_cambia_solo_lo_suyo_y_se_lee_igual() {
        let path = env::temp_dir().join(format!("streammind-{}.env", std::process::id()));
        fs::write(&path, "# nota\nOTRA='a b'\nCLAVE=vieja\nexport CLAVE2=x").unwrap();
        let hard = r#"a"b$c\d'e #f"#.to_string();
        write_env(&path, &[("CLAVE", hard.clone()), ("CLAVE2", String::new())]).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        let read: Vec<_> = dotenvy::from_path_iter(&path)
            .unwrap()
            .map(Result::unwrap)
            .collect();
        fs::remove_file(&path).unwrap();
        assert!(text.starts_with("# nota\n"));
        assert_eq!(
            read,
            [
                ("OTRA".to_string(), "a b".to_string()),
                ("CLAVE".to_string(), hard),
                ("CLAVE2".to_string(), String::new()),
            ]
        );
    }

    #[test]
    fn la_direccion_de_mysql_conserva_la_contrasena() {
        for password in ["", "simple", "a@b:c/d?e#f", "50%25 +ñ$\"'\\"] {
            let mysql = Mysql {
                enabled: true,
                host: "localhost".into(),
                port: 3307,
                user: "ana".into(),
                password: password.into(),
                database: "streammind".into(),
            };
            let url = mysql.url().unwrap();
            assert!(Mysql::parse(url.as_str()) == mysql, "{url}");
        }
        let defaults = Mysql::parse("");
        assert!(!defaults.enabled);
        assert_eq!(
            defaults.url().unwrap().as_str(),
            "mysql://root@localhost:3306/streammind"
        );
    }
}
