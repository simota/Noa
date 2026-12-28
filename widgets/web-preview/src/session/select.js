(() => {
  const ROW = 'padding: 3px 12px; white-space: pre; cursor: default;';
  let open = null;

  const isMenu = (select) =>
    select instanceof HTMLSelectElement &&
    !select.multiple && select.size <= 1 && !select.matches(':disabled');
  const isShown = (option) => getComputedStyle(option).display !== 'none';
  const isDisabled = (option) => option.matches(':disabled');

  const close = () => {
    open?.host.remove();
    open = null;
    if (globalThis.noaSteps) noaSteps.menu = null;
  };

  const highlight = (at) => {
    if (!at) return;
    for (const { row } of open.rows) row.style.background = row.style.color = '';
    at.row.style.background = 'Highlight';
    at.row.style.color = 'HighlightText';
    at.row.scrollIntoView({ block: 'nearest', behavior: 'instant' });
    open.active = at;
  };

  const choose = (at) => {
    const { select, rows } = open;
    close();
    if (at) globalThis.noaSteps?.chose(select, at.option, rows.indexOf(at));
    if (!at || at.option.selected) return;
    at.option.selected = true;
    select.dispatchEvent(new Event('input', { bubbles: true, composed: true }));
    select.dispatchEvent(new Event('change', { bubbles: true }));
  };

  const labelled = (text, style) => {
    const row = document.createElement('div');
    row.textContent = text;
    row.style.cssText = ROW + style;
    return row;
  };

  const show = (select) => {
    close();
    select.focus();
    const host = document.createElement('div');
    const list = document.createElement('div');
    host.popover = 'manual';
    host.style.cssText =
      'all: initial; position: fixed; inset: auto; margin: 0; padding: 0; border: 0; z-index: 2147483647;';
    const { fontFamily, fontSize, colorScheme, direction } = getComputedStyle(select);
    const scheme = colorScheme === 'normal' ? 'light' : colorScheme;
    list.style.cssText =
      'box-sizing: border-box; overflow-y: auto; padding: 4px 0; border: 1px solid GrayText;' +
      'border-radius: 6px; background: Canvas; color: CanvasText; user-select: none;';
    Object.assign(list.style, { fontFamily, fontSize, colorScheme: scheme, direction });
    const rows = [];
    let group = null;
    for (const option of select.options) {
      if (!isShown(option)) continue;
      const parent = option.parentElement;
      if (parent !== group && parent instanceof HTMLOptGroupElement) {
        list.append(labelled(parent.label, 'font-weight: bold; opacity: 0.6;'));
      }
      group = parent;
      const isInGroup = parent instanceof HTMLOptGroupElement;
      const indent = isInGroup ? 'padding-inline-start: 24px;' : '';
      const row = labelled(option.label, indent + (isDisabled(option) ? 'opacity: 0.4;' : ''));
      list.append(row);
      if (!isDisabled(option)) rows.push({ option, row });
    }
    host.attachShadow({ mode: 'closed' }).append(list);
    (select.closest('dialog[open]') ?? document.documentElement).append(host);
    host.showPopover();
    const box = select.getBoundingClientRect();
    const [below, above] = [innerHeight - box.bottom, box.top];
    const isBelow = below >= Math.min(list.offsetHeight, above);
    list.style.maxHeight = Math.max(40, (isBelow ? below : above) - 4) + 'px';
    list.style.minWidth = box.width + 'px';
    list.style.maxWidth = innerWidth + 'px';
    const left = Math.max(0, Math.min(box.left, innerWidth - list.offsetWidth));
    host.style.left = left + 'px';
    host.style.top = (isBelow ? box.bottom : Math.max(0, box.top - list.offsetHeight)) + 'px';
    if (globalThis.noaSteps) noaSteps.menu = host;
    open = { select, host, list, rows, active: null, typed: '', typedAt: 0 };
    highlight(rows.find(({ option }) => option.selected) ?? rows[0]);

    const rowOf = (event) => rows.find(({ row }) => row === event.target);
    list.addEventListener('mousemove', (event) => {
      const at = rowOf(event);
      if (at && at !== open?.active) highlight(at);
    });
    list.addEventListener('click', (event) => {
      const at = rowOf(event);
      if (event.isTrusted && at) choose(at);
    });
  };

  addEventListener('mousedown', (event) => {
    if (!event.isTrusted) return;
    if (open && event.composedPath().includes(open.host)) {
      event.preventDefault();
      event.stopImmediatePropagation();
      return;
    }
    const before = open?.select;
    close();
    const select = event.composedPath().find((node) => node instanceof HTMLSelectElement);
    if (event.button !== 0 || event.ctrlKey || !isMenu(select)) return;
    const answer = (heard) => {
      if (heard !== event || event.defaultPrevented) return;
      event.preventDefault();
      if (before === select) select.focus();
      else show(select);
    };
    select.addEventListener('mousedown', answer, { once: true });
    setTimeout(() => select.removeEventListener('mousedown', answer));
  }, true);

  addEventListener('mouseup', (event) => {
    if (open && event.composedPath().includes(open.host)) event.stopImmediatePropagation();
  }, true);

  const typeAhead = (key, time) => {
    open.typed = (time - open.typedAt > 1000 ? '' : open.typed) + key.toLowerCase();
    open.typedAt = time;
    const starts = ({ option }) => option.label.trim().toLowerCase().startsWith(open.typed);
    highlight(open.rows.find(starts));
  };

  addEventListener('keydown', (event) => {
    if (!event.isTrusted || event.metaKey || event.ctrlKey) return;
    const { key } = event;
    if (!open) {
      const select = event.composedPath()[0];
      if (![' ', 'ArrowDown', 'ArrowUp'].includes(key) || !isMenu(select)) return;
      event.preventDefault();
      show(select);
      return;
    }
    if (key === 'Tab') return choose(open.active);
    event.preventDefault();
    event.stopImmediatePropagation();
    const at = open.rows.indexOf(open.active);
    const last = open.rows.length - 1;
    const isTyping = key === ' ' && open.typed && event.timeStamp - open.typedAt <= 1000;
    if (key === 'Escape') close();
    else if (key === 'Enter' || (key === ' ' && !isTyping)) choose(open.active);
    else if (key === 'ArrowDown') highlight(open.rows[Math.min(last, at + 1)]);
    else if (key === 'ArrowUp') highlight(open.rows[Math.max(0, at - 1)]);
    else if (key === 'Home') highlight(open.rows[0]);
    else if (key === 'End') highlight(open.rows[last]);
    else if (key.length === 1) typeAhead(key, event.timeStamp);
  }, true);

  addEventListener('scroll', (event) => {
    if (open && !event.composedPath().includes(open.host)) close();
  }, true);
  addEventListener('blur', (event) => {
    if (open && (event.target === open.select || event.target === window)) close();
  }, true);
  addEventListener('resize', close);
})();
