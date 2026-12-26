// Color mode, shared with the Git page: localStorage 'gitmenorah-theme' = auto (follows the system) | light | dark.
// Inside the GitMenorah app the page is a frame and the app owns the choice: it switches
// prefers-color-scheme for the whole window, so a framed page only follows that.
// Classic script loaded in <head> so it runs before the first paint; it is a file rather than an inline
// block because the page CSP only allows same-origin scripts.
(() => {
  const root = document.documentElement;
  const mq = matchMedia('(prefers-color-scheme: dark)');
  const apply = () => {
    let m = null;
    try { if (window.parent === window) m = localStorage.getItem('gitmenorah-theme'); } catch { /* storage blocked: follow the system */ }
    const t = m === 'light' || m === 'dark' ? m : mq.matches ? 'dark' : 'light';
    root.dataset.theme = t;
    root.classList.toggle('dark', t === 'dark');
  };
  window.applyTheme = apply;
  apply();
  mq.addEventListener('change', apply);
  addEventListener('storage', (e) => { if (e.key === 'gitmenorah-theme') apply(); });
})();
