const DASHBOARD_HTML_TEMPLATE: &str = include_str!("../../assets/dashboard.html");

// Built-in AIGate geometric A-Portal vector SVG and 256x256 PNG brand icon
const DEFAULT_LOGO_PNG: &[u8] = include_bytes!("../../assets/logo.png");
const DEFAULT_LOGO_SVG: &str = include_str!("../../assets/logo.svg");

pub fn default_logo_png() -> &'static [u8] {
    DEFAULT_LOGO_PNG
}

pub fn default_logo_svg() -> &'static str {
    DEFAULT_LOGO_SVG
}

fn sanitize_token(token: &str) -> String {
    token
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '-'))
        .collect()
}

fn escape_html(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub fn render_dashboard_html(brand_title: &str, ops_token: &str, guest_page: bool) -> String {
    let safe_token = if guest_page {
        String::new()
    } else {
        sanitize_token(ops_token)
    };
    let safe_brand = escape_html(if brand_title.trim().is_empty() {
        "AIGate"
    } else {
        brand_title.trim()
    });
    let (version_str, repo_url, image_repo) = if guest_page {
        ("", String::new(), String::new())
    } else {
        let repo_raw = std::env::var("GITHUB_REPO")
            .unwrap_or_else(|_| crate::ops::DEFAULT_GITHUB_REPO.to_string());
        let repo_slug = crate::ops::sanitize_github_repo_slug(&repo_raw);
        let r_url = escape_html(&format!("https://github.com/{}", repo_slug));
        let i_repo = escape_html(&crate::ops::updater::resolve_image_repo(&repo_slug));
        (crate::config::SERVICE_VERSION, r_url, i_repo)
    };
    DASHBOARD_HTML_TEMPLATE
        .replace("__AIGATE_OPS_TOKEN__", &safe_token)
        .replace("__AIGATE_GUEST_PAGE__", if guest_page { "1" } else { "0" })
        .replace("__AIGATE_VERSION__", version_str)
        .replace("__AIGATE_REPO_URL__", &repo_url)
        .replace("__AIGATE_IMAGE_REPO__", &image_repo)
        .replace("{{BRAND_TITLE}}", &safe_brand)
}

pub fn render_status_disabled_html(brand_title: &str) -> String {
    let safe_brand = escape_html(if brand_title.trim().is_empty() {
        "AIGate"
    } else {
        brand_title.trim()
    });
    STATUS_DISABLED_HTML_TEMPLATE
        .replace("{{BRAND_TITLE}}", &safe_brand)
        .replace("__AIGATE_VERSION__", crate::config::SERVICE_VERSION)
}

pub fn render_login_html(brand_title: &str) -> String {
    let safe_brand = escape_html(if brand_title.trim().is_empty() {
        "AIGate"
    } else {
        brand_title.trim()
    });
    LOGIN_HTML_TEMPLATE
        .replace("{{BRAND_TITLE}}", &safe_brand)
        .replace("__AIGATE_VERSION__", crate::config::SERVICE_VERSION)
}

const LOGIN_HTML_TEMPLATE: &str = r#"<!doctype html>
<html lang="zh-CN" data-theme="dark">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <meta name="robots" content="noindex, nofollow, noarchive, nosnippet" />
  <title>{{BRAND_TITLE}}</title>
  <link rel="icon" type="image/svg+xml" href="/ops/logo.svg?v=__AIGATE_VERSION__" />
  <link rel="alternate icon" type="image/png" href="/ops/logo.png?v=__AIGATE_VERSION__" />
  <script>
    try {
      var pref = localStorage.getItem("aigate-ops-theme-pref");
      var theme = (pref === "light" || pref === "dark")
        ? pref
        : ((window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches) ? "dark" : "light");
      document.documentElement.dataset.theme = theme;
      document.documentElement.style.colorScheme = theme;
      function _matchLang(tag) {
        if (!tag) return "";
        var l = String(tag).trim().toLowerCase().replace(/_/g, "-");
        if (l === "zh-tw" || l === "zh-hk" || l === "zh-mo" || l.indexOf("zh-hant") === 0) return "zh-TW";
        if (l === "zh" || l.indexOf("zh-") === 0) return "zh-CN";
        var p = l.split("-")[0];
        return ({ en: 1, ja: 1, ko: 1, fr: 1, de: 1, ru: 1, vi: 1 })[p] ? p : "";
      }
      var effLang = _matchLang(localStorage.getItem("aigate-locale"));
      if (!effLang) {
        var navs = (navigator.languages && navigator.languages.length) ? navigator.languages : [navigator.language || ""];
        for (var i = 0; i < navs.length; i++) {
          effLang = _matchLang(navs[i]);
          if (effLang) break;
        }
      }
      document.documentElement.lang = effLang || "en";
    } catch (e) {}
  </script>
  <style>
    :root,
    html[data-theme="dark"] {
      color-scheme: dark;
      --st-radius-sm: 10px;
      --st-radius-xl: 20px;
      --st-ease-out: cubic-bezier(0.16, 1, 0.3, 1);
      --st-bg: #171719;
      --st-card: #202024;
      --st-inset: #18181c;
      --st-capsule-track: rgba(255, 255, 255, 0.055);
      --st-border: rgba(255, 255, 255, 0.085);
      --st-border-strong: rgba(255, 255, 255, 0.145);
      --st-border-focus: rgba(255, 255, 255, 0.30);
      --st-text: #f5f5f7;
      --st-text-2: #cccbd4;
      --st-text-3: #8c8c99;
      --st-cta: #f4f4f6;
      --st-cta-hover: #ffffff;
      --st-cta-fg: #151517;
      --st-danger: #f87171;
      --st-danger-soft: rgba(248, 113, 113, 0.13);
      --st-ok: #34d399;
      --st-ok-soft: rgba(52, 211, 153, 0.13);
      --st-popover: rgba(30, 30, 35, 0.96);
      --st-shadow-float: 0 22px 56px rgba(0, 0, 0, 0.56), 0 0 0 1px rgba(255, 255, 255, 0.05);
      --st-shadow-popover: 0 16px 42px rgba(0, 0, 0, 0.52), 0 0 0 1px rgba(255, 255, 255, 0.06);
      --st-logo-tile: #101b24;
      --st-logo-border: #223342;
      --st-logo-big: #f5faf9;
      --st-logo-small: #47e7b3;
    }
    html[data-theme="light"] {
      color-scheme: light;
      --st-bg: #ffffff;
      --st-card: #ffffff;
      --st-inset: #f5f5f7;
      --st-capsule-track: rgba(24, 24, 27, 0.052);
      --st-border: rgba(24, 24, 27, 0.085);
      --st-border-strong: rgba(24, 24, 27, 0.145);
      --st-border-focus: rgba(24, 24, 27, 0.34);
      --st-text: #18181b;
      --st-text-2: #3f3f46;
      --st-text-3: #71717a;
      --st-cta: #18181b;
      --st-cta-hover: #27272a;
      --st-cta-fg: #fafafa;
      --st-danger: #dc2626;
      --st-danger-soft: rgba(220, 38, 38, 0.09);
      --st-ok: #059669;
      --st-ok-soft: rgba(16, 185, 129, 0.10);
      --st-popover: rgba(255, 255, 255, 0.98);
      --st-shadow-float: 0 18px 48px rgba(24, 24, 27, 0.10), 0 0 0 1px rgba(24, 24, 27, 0.06);
      --st-shadow-popover: 0 14px 36px rgba(24, 24, 27, 0.12), 0 0 0 1px rgba(24, 24, 27, 0.05);
      --st-logo-tile: #ffffff;
      --st-logo-border: #dfe6ec;
      --st-logo-big: #101b24;
      --st-logo-small: #10b981;
    }
    *, *::before, *::after { box-sizing: border-box; margin: 0; padding: 0; -webkit-tap-highlight-color: transparent; }
    html, body {
      min-height: 100dvh;
      background: var(--st-bg);
      color: var(--st-text);
      font-family: Inter, -apple-system, BlinkMacSystemFont, "PingFang SC", "Hiragino Sans GB", "Microsoft YaHei", sans-serif;
      font-size: 13px;
      -webkit-font-smoothing: antialiased;
    }
    body { display: flex; align-items: center; justify-content: center; padding: 20px; }
    .mono { font-family: ui-monospace, SFMono-Regular, Menlo, Monaco, Consolas, monospace; }
    .login-shell {
      width: 100%;
      max-width: 356px;
      background: var(--st-card);
      border: 1px solid var(--st-border-strong);
      border-radius: var(--st-radius-xl);
      box-shadow: var(--st-shadow-float);
      padding: 22px 22px 24px;
      display: flex;
      flex-direction: column;
      gap: 16px;
      animation: ka-enter 180ms var(--st-ease-out) both;
    }
    @keyframes ka-enter {
      from { opacity: 0; transform: translateY(6px) scale(0.985); }
      to { opacity: 1; transform: translateY(0) scale(1); }
    }
    .login-head {
      display: flex;
      align-items: center;
      justify-content: space-between;
      gap: 10px;
    }
    .brand-left { display: flex; align-items: center; gap: 9px; min-width: 0; }
    .ka-mascot { width: 22px; height: 22px; display: block; flex-shrink: 0; }
    .ka-logo-tile { fill: var(--st-logo-tile); stroke: var(--st-logo-border); transition: fill 0.18s, stroke 0.18s; }
    .ka-logo-big { fill: var(--st-logo-big); transition: fill 0.18s; }
    .ka-logo-small { fill: var(--st-logo-small); transition: fill 0.18s; }
    .brand-title { font-size: 16px; font-weight: 700; letter-spacing: -0.025em; white-space: nowrap; overflow: hidden; text-overflow: ellipsis; }
    .login-head-acts { display: flex; align-items: center; gap: 4px; flex-shrink: 0; }
    .ka-lang-wrap { position: relative; display: inline-flex; align-items: center; }
    .ka-lang-btn {
      height: 28px; padding: 0 8.5px; border-radius: 999px;
      border: 1px solid var(--st-border); background: transparent; color: var(--st-text-3);
      font-size: 11px; font-weight: 600; cursor: pointer; display: inline-flex; align-items: center; justify-content: center; gap: 4px;
      transition: background 0.15s, color 0.15s, border-color 0.15s; flex-shrink: 0;
    }
    .ka-lang-btn:hover, .ka-lang-btn.is-open { background: var(--st-capsule-track); color: var(--st-text); border-color: var(--st-border-strong); }
    .ka-lang-popover {
      position: absolute; top: calc(100% + 6px); right: 0; z-index: 40;
      min-width: 146px; padding: 5px; border-radius: 14px;
      background: var(--st-popover); backdrop-filter: blur(20px); -webkit-backdrop-filter: blur(20px);
      border: 1px solid var(--st-border-strong); box-shadow: var(--st-shadow-popover);
      display: none; flex-direction: column; gap: 2px;
    }
    .ka-lang-popover.open { display: flex; }
    .ka-lang-opt {
      width: 100%; min-height: 30px; padding: 4px 11px; border-radius: 999px; border: 0; background: transparent;
      font: inherit; font-size: 12px; color: var(--st-text-2); text-align: left;
      display: flex; align-items: center; justify-content: space-between; gap: 8px; cursor: pointer;
    }
    .ka-lang-opt:hover { background: var(--st-capsule-track); color: var(--st-text); }
    .ka-lang-opt.is-selected { background: var(--st-ok-soft); color: var(--st-ok); font-weight: 600; }
    .ka-ghost-icon {
      width: 32px; height: 32px; border-radius: 999px; border: 0; background: transparent;
      color: var(--st-text-3); display: inline-flex; align-items: center; justify-content: center;
      cursor: pointer; transition: background 0.15s, color 0.15s; flex-shrink: 0;
    }
    .ka-ghost-icon:hover { background: var(--st-capsule-track); color: var(--st-text); }
    .ka-input {
      width: 100%; height: 40px; padding: 0 16px; border-radius: 999px;
      border: 1px solid var(--st-border-strong); background: var(--st-inset); color: var(--st-text);
      font: inherit; font-size: 13px; outline: none; transition: border-color 0.15s, box-shadow 0.15s;
    }
    .ka-input:focus { border-color: var(--st-border-focus); }
    .ka-input:-webkit-autofill,
    .ka-input:-webkit-autofill:hover,
    .ka-input:-webkit-autofill:focus {
      -webkit-text-fill-color: var(--st-text);
      -webkit-box-shadow: 0 0 0 1000px var(--st-inset) inset;
      box-shadow: 0 0 0 1000px var(--st-inset) inset;
      caret-color: var(--st-text);
      transition: background-color 99999s ease-out 0s;
    }
    .err-box {
      display: none; padding: 8px 14px; border-radius: 999px; background: var(--st-danger-soft);
      border: 1px solid rgba(248, 113, 113, 0.25); color: var(--st-danger); font-size: 12px; line-height: 1.4;
      text-align: center;
    }
    .err-box.show { display: block; }
    .ka-btn-primary {
      width: 100%; height: 40px; border-radius: 999px; border: 1px solid var(--st-cta);
      background: var(--st-cta); color: var(--st-cta-fg); font: inherit; font-size: 13px; font-weight: 650;
      cursor: pointer; display: inline-flex; align-items: center; justify-content: center;
      transition: background 0.15s, border-color 0.15s, opacity 0.15s;
    }
    .ka-btn-primary:hover:not(:disabled) { background: var(--st-cta-hover); border-color: var(--st-cta-hover); }
    .ka-btn-primary:disabled { opacity: 0.5; cursor: not-allowed; }
  </style>
</head>
<body>
  <form class="login-shell" id="loginForm">
    <header class="login-head">
      <div class="brand-left">
        <svg class="ka-mascot" viewBox="0 0 72 72" width="22" height="22" role="img" aria-label="{{BRAND_TITLE}}">
          <path class="ka-logo-big" d="M36.00 3.00 L45.71 23.44 L39.61 36.28 L36.00 28.68 L16.85 69.00 L4.65 69.00 Z" />
          <path class="ka-logo-small" d="M48.59 29.50 L67.35 69.00 L56.75 69.00 L48.59 51.82 L40.43 69.00 L29.83 69.00 Z" />
        </svg>
        <span class="brand-title">{{BRAND_TITLE}}</span>
      </div>
      <div class="login-head-acts">
        <div class="ka-lang-wrap" id="langWrap">
          <button type="button" class="ka-lang-btn" id="btnLang" title="Language">
            <svg width="13" height="13" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M12 2a14.5 14.5 0 0 0 0 20 14.5 14.5 0 0 0 0-20"/><path d="M2 12h20"/></svg>
            <span class="mono" id="langShort">EN</span>
          </button>
          <div class="ka-lang-popover" id="langMenu" role="listbox"></div>
        </div>
        <button type="button" class="ka-ghost-icon" id="btnTheme" title="Theme"></button>
      </div>
    </header>
    <input class="ka-input mono" id="pwdInput" type="password" autocomplete="current-password" placeholder="Enter access password" required autofocus />
    <div class="err-box" id="errMsg"></div>
    <button class="ka-btn-primary" id="btnLogin" type="submit">Sign In</button>
  </form>
  <script>
    const MONITOR = '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><rect x="2" y="3" width="20" height="14" rx="2"/><path d="M8 21h8"/><path d="M12 17v4"/></svg>';
    const SUN = '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="4"/><path d="M12 2v2"/><path d="M12 20v2"/><path d="m4.93 4.93 1.41 1.41"/><path d="m17.66 17.66 1.41 1.41"/><path d="M2 12h2"/><path d="M20 12h2"/><path d="m6.34 17.66-1.41 1.41"/><path d="m19.07 4.93-1.41 1.41"/></svg>';
    const MOON = '<svg width="15" height="15" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.85" stroke-linecap="round" stroke-linejoin="round"><path d="M12 3a6 6 0 0 0 9 9 9 9 0 1 1-9-9Z"/></svg>';
    const CHK = '<svg width="12" height="12" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2.5" stroke-linecap="round" stroke-linejoin="round"><polyline points="20 6 9 17 4 12"/></svg>';
    const LOCALES = [
      ["zh-CN", "简体中文", "简"],
      ["zh-TW", "繁體中文", "繁"],
      ["en", "English", "EN"],
      ["ja", "日本語", "JA"],
      ["ko", "한국어", "KO"],
      ["fr", "Français", "FR"],
      ["de", "Deutsch", "DE"],
      ["ru", "Русский", "RU"],
      ["vi", "Tiếng Việt", "VI"]
    ];
    const DICT = {
      "zh-CN": { ph: "请输入访问密码", login: "登录", ver: "验证中...", bad: "密码错误，请重试", net: "网络连接失败，请检查服务状态", ts: "主题：跟随系统", tl: "主题：浅色模式", td: "主题：深色模式" },
      "zh-TW": { ph: "請輸入存取密碼", login: "登入", ver: "驗證中...", bad: "密碼錯誤，請重試", net: "網路連線失敗，請檢查服務狀態", ts: "主題：跟隨系統", tl: "主題：淺色模式", td: "主題：深色模式" },
      en: { ph: "Enter access password", login: "Sign In", ver: "Verifying...", bad: "Incorrect password, please retry", net: "Network error, check service status", ts: "Theme: System", tl: "Theme: Light", td: "Theme: Dark" },
      ja: { ph: "アクセスパスワードを入力", login: "ログイン", ver: "確認中...", bad: "パスワードが正しくありません", net: "ネットワークエラー。サービス状態を確認してください", ts: "テーマ：システム設定", tl: "テーマ：ライト", td: "テーマ：ダーク" },
      ko: { ph: "액세스 비밀번호 입력", login: "로그인", ver: "확인 중...", bad: "비밀번호가 올바르지 않습니다", net: "네트워크 오류. 서비스 상태를 확인하세요", ts: "테마: 시스템 설정", tl: "테마: 라이트", td: "테마: 다크" },
      fr: { ph: "Mot de passe d'accès", login: "Connexion", ver: "Vérification...", bad: "Mot de passe incorrect", net: "Erreur réseau, vérifiez le service", ts: "Thème : Système", tl: "Thème : Clair", td: "Thème : Sombre" },
      de: { ph: "Zugangspasswort eingeben", login: "Anmelden", ver: "Prüfung...", bad: "Falsches Passwort, bitte erneut versuchen", net: "Netzwerkfehler, Dienststatus prüfen", ts: "Design: System", tl: "Design: Hell", td: "Design: Dunkel" },
      ru: { ph: "Введите пароль доступа", login: "Войти", ver: "Проверка...", bad: "Неверный пароль, повторите попытку", net: "Ошибка сети, проверьте состояние сервиса", ts: "Тема: Системная", tl: "Тема: Светлая", td: "Тема: Тёмная" },
      vi: { ph: "Nhập mật khẩu truy cập", login: "Đăng nhập", ver: "Đang xác thực...", bad: "Mật khẩu không đúng, vui lòng thử lại", net: "Lỗi mạng, vui lòng kiểm tra dịch vụ", ts: "Giao diện: Hệ thống", tl: "Giao diện: Sáng", td: "Giao diện: Tối" }
    };
    let curLocale = DICT[document.documentElement.lang] ? document.documentElement.lang : "en";
    let themePref = "system";
    try {
      const savedPref = localStorage.getItem("aigate-ops-theme-pref");
      if (savedPref === "light" || savedPref === "dark" || savedPref === "system") themePref = savedPref;
    } catch (e) {}
    const mq = window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)");
    function sysDark() { return Boolean(mq && mq.matches); }
    const btnTheme = document.getElementById("btnTheme");
    const langWrap = document.getElementById("langWrap");
    const btnLang = document.getElementById("btnLang");
    const langShort = document.getElementById("langShort");
    const langMenu = document.getElementById("langMenu");
    const form = document.getElementById("loginForm");
    const pwdInput = document.getElementById("pwdInput");
    const errMsg = document.getElementById("errMsg");
    const btn = document.getElementById("btnLogin");

    function renderLangMenu() {
      langMenu.innerHTML = LOCALES.map(([code, label]) =>
        `<button type="button" class="ka-lang-opt${code === curLocale ? " is-selected" : ""}" data-code="${code}"><span>${label}</span>${code === curLocale ? CHK : ""}</button>`
      ).join("");
    }
    function applyLocale() {
      const d = DICT[curLocale] || DICT.en;
      const meta = LOCALES.find((x) => x[0] === curLocale) || LOCALES[2];
      document.documentElement.lang = curLocale;
      langShort.textContent = meta[2];
      pwdInput.placeholder = d.ph;
      if (!btn.disabled) btn.textContent = d.login;
      renderLangMenu();
      syncThemeUi();
    }
    function syncFavicon(eff) {
      try {
        const isLight = eff === "light";
        const big = isLight ? "%23101B24" : "%23F5FAF9";
        const sm = isLight ? "%2310B981" : "%2347E7B3";
        const link = document.querySelector("link[rel='icon'][type='image/svg+xml']") || document.querySelector("link[rel='icon']");
        if (link) {
          link.href = `data:image/svg+xml,<svg xmlns='http://www.w3.org/2000/svg' viewBox='0 0 72 72'><path fill='${big}' d='M36.00 3.00 L45.71 23.44 L39.61 36.28 L36.00 28.68 L16.85 69.00 L4.65 69.00 Z'/><path fill='${sm}' d='M48.59 29.50 L67.35 69.00 L56.75 69.00 L48.59 51.82 L40.43 69.00 L29.83 69.00 Z'/></svg>`;
        }
      } catch (e) {}
    }
    function applyTheme() {
      const eff = (themePref === "light" || themePref === "dark") ? themePref : (sysDark() ? "dark" : "light");
      document.documentElement.dataset.theme = eff;
      document.documentElement.style.colorScheme = eff;
      syncFavicon(eff);
      syncThemeUi();
    }
    function syncThemeUi() {
      const d = DICT[curLocale] || DICT.en;
      btnTheme.innerHTML = themePref === "system" ? MONITOR : (themePref === "light" ? SUN : MOON);
      btnTheme.title = themePref === "system" ? d.ts : (themePref === "light" ? d.tl : d.td);
    }
    applyLocale();
    applyTheme();
    btnLang.addEventListener("click", (ev) => {
      ev.stopPropagation();
      const open = langMenu.classList.toggle("open");
      btnLang.classList.toggle("is-open", open);
    });
    langMenu.addEventListener("click", (ev) => {
      const opt = ev.target.closest(".ka-lang-opt");
      if (!opt) return;
      curLocale = opt.dataset.code || "en";
      try { localStorage.setItem("aigate-locale", curLocale); } catch (e) {}
      langMenu.classList.remove("open");
      btnLang.classList.remove("is-open");
      applyLocale();
    });
    document.addEventListener("click", (ev) => {
      if (!langWrap.contains(ev.target)) {
        langMenu.classList.remove("open");
        btnLang.classList.remove("is-open");
      }
    });
    btnTheme.addEventListener("click", () => {
      const darkNow = sysDark();
      if (themePref === "system") themePref = darkNow ? "light" : "dark";
      else if (themePref === "light") themePref = darkNow ? "dark" : "system";
      else themePref = darkNow ? "system" : "light";
      try { localStorage.setItem("aigate-ops-theme-pref", themePref); } catch (e) {}
      applyTheme();
    });
    if (mq && typeof mq.addEventListener === "function") {
      mq.addEventListener("change", () => { if (themePref === "system") applyTheme(); });
    }
    form.addEventListener("submit", async (e) => {
      e.preventDefault();
      const d = DICT[curLocale] || DICT.en;
      errMsg.textContent = "";
      errMsg.classList.remove("show");
      btn.disabled = true;
      btn.textContent = d.ver;
      try {
        const res = await fetch("/ops/login", {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ password: pwdInput.value })
        });
        const data = await res.json().catch(() => ({}));
        if (res.ok && data.ok) {
          location.replace("/ops/dashboard");
          return;
        }
        errMsg.textContent = data.error || d.bad;
        errMsg.classList.add("show");
      } catch (_) {
        errMsg.textContent = d.net;
        errMsg.classList.add("show");
      } finally {
        btn.disabled = false;
        btn.textContent = (DICT[curLocale] || DICT.en).login;
      }
    });
  </script>
</body>
</html>
"#;

const STATUS_DISABLED_HTML_TEMPLATE: &str = r#"<!doctype html>
<html lang="zh-CN" data-theme="dark">
<head>
  <meta charset="UTF-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1.0" />
  <meta name="robots" content="noindex, nofollow, noarchive, nosnippet" />
  <title>{{BRAND_TITLE}}</title>
  <link rel="icon" type="image/svg+xml" href="/ops/logo.svg?v=__AIGATE_VERSION__" />
  <link rel="alternate icon" type="image/png" href="/ops/logo.png?v=__AIGATE_VERSION__" />
  <script>
    try {
      var pref = localStorage.getItem("aigate-ops-theme-pref");
      var theme = (pref === "light" || pref === "dark")
        ? pref
        : ((window.matchMedia && window.matchMedia("(prefers-color-scheme: dark)").matches) ? "dark" : "light");
      document.documentElement.dataset.theme = theme;
      document.documentElement.style.colorScheme = theme;
      function _matchLang(tag) {
        if (!tag) return "";
        var l = String(tag).trim().toLowerCase().replace(/_/g, "-");
        if (l === "zh-tw" || l === "zh-hk" || l === "zh-mo" || l.indexOf("zh-hant") === 0) return "zh-TW";
        if (l === "zh" || l.indexOf("zh-") === 0) return "zh-CN";
        var p = l.split("-")[0];
        return ({ en: 1, ja: 1, ko: 1, fr: 1, de: 1, ru: 1, vi: 1 })[p] ? p : "";
      }
      var effLang = _matchLang(localStorage.getItem("aigate-locale"));
      if (!effLang) {
        var navs = (navigator.languages && navigator.languages.length) ? navigator.languages : [navigator.language || ""];
        for (var i = 0; i < navs.length; i++) {
          effLang = _matchLang(navs[i]);
          if (effLang) break;
        }
      }
      document.documentElement.lang = effLang || "en";
    } catch (e) {}
  </script>
  <style>
    :root, html[data-theme="dark"] {
      color-scheme: dark;
      --st-bg: #171719; --st-card: #202024; --st-border: rgba(255,255,255,0.12);
      --st-text: #f5f5f7; --st-text-3: #8c8c99;
      --st-logo-tile: #101b24; --st-logo-border: #223342; --st-logo-big: #f5faf9; --st-logo-small: #47e7b3;
    }
    html[data-theme="light"] {
      color-scheme: light;
      --st-bg: #ffffff; --st-card: #ffffff; --st-border: rgba(24,24,27,0.12);
      --st-text: #18181b; --st-text-3: #71717a;
      --st-logo-tile: #ffffff; --st-logo-border: #dfe6ec; --st-logo-big: #101b24; --st-logo-small: #10b981;
    }
    *, *::before, *::after { box-sizing: border-box; margin: 0; padding: 0; }
    html, body {
      min-height: 100dvh; background: var(--st-bg); color: var(--st-text);
      font-family: Inter, -apple-system, BlinkMacSystemFont, "PingFang SC", "Microsoft YaHei", sans-serif;
      display: flex; align-items: center; justify-content: center; padding: 20px;
    }
    .box {
      width: 100%; max-width: 360px; padding: 28px 26px; border-radius: 20px;
      background: var(--st-card); border: 1px solid var(--st-border); text-align: center;
      display: flex; flex-direction: column; align-items: center; gap: 12px;
    }
    .logo { width: 40px; height: 40px; display: block; }
    .ka-logo-tile { fill: var(--st-logo-tile); stroke: var(--st-logo-border); }
    .ka-logo-big { fill: var(--st-logo-big); }
    .ka-logo-small { fill: var(--st-logo-small); }
    h1 { font-size: 16px; font-weight: 650; }
    p { font-size: 12.5px; color: var(--st-text-3); line-height: 1.55; }
  </style>
</head>
<body>
  <main class="box">
    <svg class="logo" viewBox="0 0 72 72" width="36" height="36" role="img" aria-label="{{BRAND_TITLE}}">
      <path class="ka-logo-big" d="M36.00 3.00 L45.71 23.44 L39.61 36.28 L36.00 28.68 L16.85 69.00 L4.65 69.00 Z" />
      <path class="ka-logo-small" d="M48.59 29.50 L67.35 69.00 L56.75 69.00 L48.59 51.82 L40.43 69.00 L29.83 69.00 Z" />
    </svg>
    <h1>{{BRAND_TITLE}}</h1>
    <p id="disabledMsg">Public status page is currently disabled</p>
  </main>
  <script>
    var _dm = {
      "zh-CN": "公开服务状态页暂未开放",
      "zh-TW": "公開服務狀態頁暫未開放",
      en: "Public status page is currently disabled",
      ja: "公開ステータスページは現在無効です",
      ko: "공개 상태 페이지가 비활성화되어 있습니다",
      fr: "La page de statut publique est désactivée",
      de: "Die öffentliche Statusseite ist deaktiviert",
      ru: "Публичная страница статуса отключена",
      vi: "Trang trạng thái công khai hiện đang tắt"
    };
    document.getElementById("disabledMsg").textContent = _dm[document.documentElement.lang] || _dm.en;
  </script>
</body>
</html>
"#;
