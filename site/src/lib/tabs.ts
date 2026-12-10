/**
 * Accessible tabs: `[data-tabs]` holds `[role=tab]` buttons whose aria-controls name their
 * `[role=tabpanel]`. Arrow keys move between tabs.
 */
export function mountTabs(root: ParentNode = document) {
  for (const group of root.querySelectorAll<HTMLElement>('[data-tabs]')) {
    if (group.dataset.tabsMounted) continue;
    group.dataset.tabsMounted = '1';
    const tabs = [...group.querySelectorAll<HTMLButtonElement>('[role=tab]')];
    const select = (tab: HTMLButtonElement, focus = false) => {
      for (const t of tabs) {
        const on = t === tab;
        t.setAttribute('aria-selected', String(on));
        t.tabIndex = on ? 0 : -1;
        document.getElementById(t.getAttribute('aria-controls')!)?.toggleAttribute('hidden', !on);
      }
      if (focus) tab.focus();
      group.dispatchEvent(new CustomEvent('tabchange', { detail: { id: tab.dataset.tab } }));
    };
    for (const [i, tab] of tabs.entries()) {
      tab.addEventListener('click', () => select(tab));
      tab.addEventListener('keydown', (e) => {
        const step = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
        if (!step) return;
        e.preventDefault();
        select(tabs[(i + step + tabs.length) % tabs.length]!, true);
      });
    }
    const wanted = location.hash.slice(1);
    const initial = tabs.find((t) => t.dataset.tab === wanted) ?? tabs.find((t) => t.getAttribute('aria-selected') === 'true') ?? tabs[0];
    if (initial) select(initial);
  }
}
