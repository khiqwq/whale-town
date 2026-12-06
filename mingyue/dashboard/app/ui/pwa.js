// PWA "Install Webpage as Standalone App" Controller (Chromium WebAPK / Desktop App / Tailscale HTTPS / iOS Guide).
import { esc } from '../catalog.js';
import { showToast, dismissModal } from './modal.js';

export function isAndroidNativeApk() {
  return typeof window !== 'undefined' && Boolean(window.MingyueAndroid);
}

export function isStandaloneApp() {
  if (typeof window === 'undefined') return false;
  if (isAndroidNativeApk()) return true;
  if (window.__mingyuePwa?.installed) return true;
  if (window.navigator?.standalone === true) return true;
  return Boolean(
    window.matchMedia?.('(display-mode: standalone)').matches
    || window.matchMedia?.('(display-mode: window-controls-overlay)').matches
    || window.matchMedia?.('(display-mode: minimal-ui)').matches,
  );
}

export function canDirectPromptInstall() {
  return Boolean(window.__mingyuePwa?.prompt) && !isStandaloneApp();
}

export function detectBrowserPlatform() {
  const ua = (navigator.userAgent || '').toLowerCase();
  const isIos = /iphone|ipad|ipod/.test(ua) || (navigator.platform === 'MacIntel' && navigator.maxTouchPoints > 1);
  const isAndroid = /android/.test(ua);
  const isEdge = /edg\/|edga\/|edgios\//.test(ua);
  const isChrome = /chrome\/|crios\//.test(ua) && !isEdge;
  const isSafari = /safari\//.test(ua) && !isChrome && !isEdge;
  return { isIos, isAndroid, isEdge, isChrome, isSafari };
}

export function syncPwaInstallButtons() {
  const hideAll = isStandaloneApp();
  const hasNative = canDirectPromptInstall();

  const railBtn = document.getElementById('rail-pwa-btn');
  const mobBtn = document.getElementById('mob-pwa-btn');
  const headBtn = document.getElementById('ws-pwa-btn');

  if (railBtn) {
    railBtn.hidden = hideAll;
    railBtn.classList.toggle('is-ready', hasNative);
  }
  if (mobBtn) {
    mobBtn.hidden = hideAll;
    mobBtn.classList.toggle('is-ready', hasNative);
  }
  if (headBtn) {
    headBtn.hidden = hideAll || !hasNative;
  }
}

export async function triggerPwaInstall() {
  if (isAndroidNativeApk()) {
    showToast('当前已运行在 Android 原生保活客户端内');
    return { outcome: 'native-apk' };
  }

  const deferred = window.__mingyuePwa?.prompt;
  if (deferred) {
    try {
      await deferred.prompt();
      const choice = await deferred.userChoice;
      if (choice?.outcome === 'accepted') {
        window.__mingyuePwa.prompt = null;
        window.__mingyuePwa.installed = true;
        syncPwaInstallButtons();
        showToast('🎉 已开始安装「溟月中枢」独立应用！安装完成后可从桌面或手机主屏直接启动');
        return { outcome: 'accepted' };
      }
      showToast('已取消本次安装，随时可在左侧栏或「设置」中再次安装');
      return { outcome: 'dismissed' };
    } catch (err) {
      console.warn('[pwa] prompt failed:', err);
    }
  }

  openPwaInstallGuideModal();
  return { outcome: 'guide' };
}

export function openPwaInstallGuideModal() {
  dismissModal(null);
  const root = document.getElementById('modal-root');
  const heading = document.getElementById('modal-heading');
  const extra = document.getElementById('modal-extra-acts');
  const content = document.getElementById('modal-content');
  const footer = document.getElementById('modal-footer');
  if (!root || !heading || !content) return;

  const { isIos, isAndroid, isEdge } = detectBrowserPlatform();
  const secureOk = Boolean(window.isSecureContext);
  const swOk = Boolean(navigator.serviceWorker?.controller);
  const standalone = isStandaloneApp();

  heading.textContent = standalone ? '已作为独立应用运行' : '将网页安装为独立桌面 / 手机应用';
  extra.innerHTML = standalone
    ? '<span class="badge emerald">Standalone 已激活</span>'
    : '<span class="badge gold">PWA 独立窗口</span>';
  footer.hidden = true;

  let stepsHtml = '';
  if (standalone) {
    stepsHtml = `
      <div class="bento-card accent-gold">
        <b>✓ 当前已处于无地址栏独立应用窗口</b>
        <p class="fg-2" style="margin-top:6px;font-size:12.5px">已去除浏览器地址栏与标签页干扰，支持独立任务栏/桌面图标、全屏海岛视野与快捷跳转。</p>
      </div>
    `;
  } else if (!secureOk) {
    stepsHtml = `
      <div class="bento-card accent-coral">
        <b>⚠️ 当前访问地址非安全上下文（${esc(window.location.origin)}）</b>
        <p class="fg-2" style="margin-top:6px;font-size:12.5px;line-height:1.65">
          浏览器安全规范要求必须通过 <code>http://127.0.0.1:8787</code>、<code>http://localhost:8787</code> 或 <b>Tailscale HTTPS（<code>https://*.ts.net</code>）</b> 访问时，才允许将网页打包安装为独立应用（否则手机 Edge/Chrome 会提示「无法安装此应用」）。
        </p>
      </div>
    `;
  } else if (isIos) {
    stepsHtml = `
      <div class="bento-card accent-gold">
        <b>iPhone / iPad 安装步骤（Safari / Edge）</b>
        <ol class="pwa-step-list">
          <li>点击浏览器底栏或右上角的 <b>「分享」</b> 图标（方框向上箭头）</li>
          <li>向下滑动菜单，选择 <b>「添加到主屏幕 (Add to Home Screen)」</b></li>
          <li>点击右上角 <b>「添加」</b>，即可从主屏幕以全屏独立 App 打开溟月中枢</li>
        </ol>
      </div>
    `;
  } else if (isAndroid && isEdge) {
    stepsHtml = `
      <div class="bento-card accent-gold">
        <b>Android Microsoft Edge 安装步骤</b>
        <ol class="pwa-step-list">
          <li>点击右下角菜单按钮 <b>「≡」</b> 打开工具面板</li>
          <li>点击 <b>「添加到手机」</b>（或「安装并创建快捷方式」）</li>
          <li>选择第一项 <b>「安装」</b>（已内置 192/512 高清图标与离线壳，支持完整 WebAPK 独立应用安装）</li>
        </ol>
        <p class="muted" style="margin-top:8px;font-size:11.5px">提示：若需在安卓手机本机后台 24h 离线运行 Rust 中枢引擎，也推荐直接安装本项目的原生保活 <code>.apk</code> 安装包。</p>
      </div>
    `;
  } else if (isAndroid) {
    stepsHtml = `
      <div class="bento-card accent-gold">
        <b>Android Chrome / 浏览器安装步骤</b>
        <ol class="pwa-step-list">
          <li>点击右上角菜单按钮 <b>「⋮」</b></li>
          <li>点击 <b>「安装应用 (Install app)」</b> 或「添加到主屏幕」→ 选择 <b>「安装」</b></li>
          <li>安装完成后将生成独立桌面图标，无浏览器地址栏全屏运行</li>
        </ol>
      </div>
    `;
  } else {
    stepsHtml = `
      <div class="bento-card accent-gold">
        <b>Windows / macOS / Linux 桌面浏览器安装步骤</b>
        <ol class="pwa-step-list">
          <li>在 Chrome 或 Edge 地址栏右侧，点击 <b>「安装溟月中枢」</b> 图标（带加号的显示器图标）</li>
          <li>或点击右上角菜单 <b>「⋯ / ⋮」 → 「应用 (Apps)」 → 「将此站点作为应用安装」</b></li>
          <li>勾选固定到任务栏/桌面，即可获得零地址栏原生级独立窗口</li>
        </ol>
      </div>
    `;
  }

  content.innerHTML = `
    ${stepsHtml}
    <div class="bento-card subtle" style="margin-bottom:0">
      <div class="sec-head" style="margin-top:0">PWA 应用安装就绪自检</div>
      <div class="row-wrap" style="gap:6px">
        <span class="badge ${secureOk ? 'emerald' : 'coral'}">${secureOk ? '✓ 安全上下文 (localhost / HTTPS)' : '✕ 需 localhost 或 HTTPS'}</span>
        <span class="badge ${swOk ? 'emerald' : 'amber'}">${swOk ? '✓ Service Worker 已接管' : '⟳ Service Worker 注册中（刷新一次即可就绪）'}</span>
        <span class="badge emerald">✓ 192 / 512 PNG & Maskable 图标就绪</span>
      </div>
      ${!swOk && secureOk ? `
        <div class="row-between" style="margin-top:10px">
          <span class="muted" style="font-size:12px">首次打开刚完成离线壳缓存，刷新页面后即可激活浏览器一键安装提示：</span>
          <button type="button" class="btn primary" id="btn-pwa-reload">立即刷新激活</button>
        </div>
      ` : ''}
    </div>
  `;

  root.hidden = false;
  document.getElementById('btn-pwa-reload')?.addEventListener('click', () => {
    window.location.reload();
  });
}

export function initPwaInstallController(onStateChange) {
  const refresh = () => {
    syncPwaInstallButtons();
    onStateChange?.();
  };
  window.addEventListener('mingyue:pwa-state', refresh);
  window.matchMedia?.('(display-mode: standalone)')?.addEventListener?.('change', refresh);
  syncPwaInstallButtons();
}
