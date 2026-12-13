// A non-interactive popover can wrap one profile menu. A desktop adapter
// supplies its own shadow-aware traversal and site-specific link matcher.
// Keep this function self-contained for bundling in a browser evaluation.
// A match identifies the menu only. The caller must still check the account.
// Keep the returned snapshot inside the page, never in logs or receipts.
export function profileMenuGuard({ contains, controls, profileLinks, visible, names, openers }) {
  function capture(surfaces, anchors, opener) {
    if (surfaces.length !== 2 || anchors.size !== 1) return null;
    const shell = surfaces.find(node => node.matches('[popover]:popover-open'));
    const menu = surfaces.find(node => node.matches('[role="menu"]'));
    if (!shell || !menu || shell === menu || !contains(shell, menu)) return null;
    if (!shell.matches('div:not([role]),div[role="presentation"],div[role="none"]')
      || shell.matches('[onclick],[contenteditable]:not([contenteditable="false"]),[tabindex]:not([tabindex="-1"])')
      || (!anchors.has(menu) && !anchors.has(shell))
      || controls(shell).some(node => node !== shell && !contains(menu, node))) return null;

    const links = profileLinks(shell);
    const link = links[0];
    if (links.length !== 1 || !contains(menu, link) || !visible(link) || !link.href) return null;
    const buttons = openers();
    if (buttons.length !== 1 || buttons[0] !== opener) return null;
    const ids = ['aria-controls', 'aria-owns'].map(key => opener.getAttribute(key))
      .filter(value => value !== null);
    const named = surfaces.filter(node => names(node, opener));
    if (ids.length && (ids.length !== 1 || named.length !== 1 || ids[0].trim() !== named[0].id)) return null;
    return { shell, menu, opener, link, href: link.href, binding: named[0] || null, text: menu.innerText };
  }

  function same(a, b) {
    return !!a && !!b && a.shell === b.shell && a.menu === b.menu && a.opener === b.opener
      && a.link === b.link && a.href === b.href && a.binding === b.binding && a.text === b.text;
  }

  // Check again between account validation and dismissal. Closing both
  // layers is mandatory. A remaining shell cannot count as a closed menu.
  function unchangedWhileOpen(snapshot, surfaces) {
    return same(snapshot, capture(surfaces, new Set([snapshot.menu]), snapshot.opener));
  }
  return { capture, same, unchangedWhileOpen };
}
