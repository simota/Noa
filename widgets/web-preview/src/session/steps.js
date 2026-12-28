
  const longest = 120;
  const MOST_TEXT = 20000;
  const FAR = 8;
  const MOST_OF_A_GENERIC_NAME = 40;
  const steps = (globalThis.noaSteps = { menu: null, chose: null });
  const isFramed = window !== window.top;
  const ACTED_ON = ['a[href]', 'button', 'summary', ...['button', 'link', 'tab', 'menuitem',
    'menuitemcheckbox', 'menuitemradio', 'option', 'checkbox', 'radio', 'switch']
    .map((role) => `[role="${role}"]`)].join();
  const HIDDEN = ['current-password', 'new-password', 'one-time-code'];
  const TYPED = ['text', 'search', 'url', 'tel', 'email', 'password', 'number'];
  const PRESSED = ['button', 'submit', 'reset', 'image', 'checkbox', 'radio', 'file'];
  const NAMES = { ' ': 'Space' };
  const MODIFIERS = ['Shift', 'Control', 'Alt', 'Meta', 'CapsLock', 'AltGraph', 'Fn'];
  const EDITS = ['a', 'c', 'v', 'x', 'y', 'z'];

  const originOf = (event) => event.composedPath()[0];
  const isElement = (node) => node instanceof Element;
  const within = (event, selector) =>
    event.composedPath().find((node) => isElement(node) && matches(node, selector));
  const isInMenu = (event) => steps.menu !== null && event.composedPath().includes(steps.menu);
  const say = (deed, element, told) => {
    const place = isElement(element) ? told.place ?? placeOf(element) : null;
    const isInShadow = place !== null && place.selector.includes(' >>> ');
    const obstacle = isFramed ? 'frame' : isInShadow ? 'shadow_root' : told.obstacle ?? null;
    globalThis.noaStep(JSON.stringify({ ...told, deed, element: place, place: undefined, obstacle }));
  };
  const placeOf = (element) => {
    const [role, tag] = [roleOf(element), nameOf(element)];
    const isWholePage = element === document.body || element === document.documentElement;
    const whole = isWholePage ? '' : nameFor(element);
    const name = role === 'generic' ? whole.slice(0, MOST_OF_A_GENERIC_NAME) : whole;
    return { role, name, tag, selector: selectorOf(element) };
  };

  const fieldOf = (event) => {
    const origin = originOf(event);
    if (!isElement(origin)) return null;
    const name = nameOf(origin);
    if (name === 'textarea') return origin;
    if (name === 'input') return PRESSED.includes(typeOf(origin)) ? null : origin;
    let host = null;
    for (const node of event.composedPath()) {
      if (!(node instanceof HTMLElement) || !node.isContentEditable) break;
      host = node;
    }
    return host;
  };
  const isTyped = (field) => nameOf(field) !== 'input' || TYPED.includes(typeOf(field));
  const wasHidden = new WeakSet();
  const namesOfHidden = new Set();
  const namesOf = (field) =>
    ['id', 'name'].map((name) => attribute(field, name)).filter((name) => name);
  const hide = (field) => {
    wasHidden.add(field);
    for (const name of namesOf(field)) namesOfHidden.add(name);
  };
  const seeWhatIsHidden = () =>
    Document.prototype.querySelectorAll.call(document, 'input[type=password i]').forEach(hide);
  const isSecret = (field) => {
    if (typeOf(field) === 'password') hide(field);
    const asked = (attribute(field, 'autocomplete') ?? '').toLowerCase().split(/\s+/);
    return wasHidden.has(field) || namesOf(field).some((name) => namesOfHidden.has(name)) ||
      asked.some((token) => HIDDEN.includes(token) || token.startsWith('cc-'));
  };

  let down = null;
  let armed = null;
  const pointed = (event) => {
    const origin = originOf(event);
    if (!isElement(origin)) return null;
    const menu = within(event, 'select');
    if (menu) return null;
    const field = fieldOf(event);
    if (field) return isTyped(field) ? field : null;
    return within(event, ACTED_ON) ?? origin;
  };
  const closest = (element, selector) => Element.prototype.closest.call(element, selector);
  const spotIn = (element, { clientX, clientY }) => {
    const { x, y, width, height } = boxOf(element);
    if (!width || !height) return undefined;
    const hit = document.elementFromPoint(x + width / 2, y + height / 2);
    const isHit = hit && (hit === element || (closest(hit, ACTED_ON) ?? hit) === element ||
      element.isContentEditable && element.contains(hit));
    const isLeftToTheCentre = !hit && matches(element, ACTED_ON + ', input, textarea');
    if ((isHit || isLeftToTheCentre) && nameOf(element) !== 'canvas') return undefined;
    const share = (at, from, size) => Math.min(1, Math.max(0, (at - from) / size));
    return [share(clientX, x, width), share(clientY, y, height)];
  };

  addEventListener('pointerdown', (event) => {
    if (!event.isTrusted) return;
    armed = null;
    const element = isInMenu(event) ? null : pointed(event);
    down = { x: event.clientX, y: event.clientY, element };
    if (element) {
      down.place = placeOf(element);
      down.spot = spotIn(element, event);
    }
    seeWhatIsHidden();
  }, true);

  addEventListener('pointerup', (event) => {
    if (!event.isTrusted || !down) return;
    const isFar = Math.hypot(event.clientX - down.x, event.clientY - down.y) > FAR;
    if (!isFar) {
      armed = down;
    } else if (down.element && String(getSelection() ?? '') === '') {
      const field = fieldOf(event);
      if (!field) say('drag', down.element, { place: down.place, obstacle: 'gesture' });
    }
    down = null;
  }, true);

  const onClick = (event) => {
    const at = armed;
    if (!event.isTrusted || !at) return;
    armed = null;
    if (!at.element || isInMenu(event)) return;
    const element = pointed(event);
    if (!element) return;
    const hasModifier = event.shiftKey || event.ctrlKey || event.altKey || event.metaKey;
    say('click', element, {
      place: element === at.element ? at.place : undefined,
      spot: element === at.element ? at.spot : spotIn(element, event),
      button: event.button,
      count: event.detail,
      obstacle: hasModifier ? 'modifiers' : null,
    });
  };
  addEventListener('click', onClick, true);
  addEventListener('auxclick', onClick, true);

  let known = null;
  addEventListener('input', (event) => {
    if (!event.isTrusted) return;
    const origin = originOf(event);
    if (origin instanceof HTMLSelectElement) {
      const option = origin.selectedOptions[0];
      return say('choose', origin, { option: option ? tidy(option.label) : '', obstacle: 'value' });
    }
    const field = fieldOf(event);
    if (!field) return;
    if (known?.field !== field) known = { field, place: placeOf(field) };
    const told = { place: known.place };
    told.breaks_line = ['insertLineBreak', 'insertParagraph'].includes(event.inputType);
    if (isSecret(field)) return say('enter', field, { ...told, obstacle: 'secret' });
    if (!isTyped(field)) return say('enter', field, { ...told, obstacle: 'value' });
    const isPlain = ['input', 'textarea'].includes(nameOf(field));
    const text = isPlain ? field.value : field.innerText.replace(/\n$/, '');
    if (text.length > MOST_TEXT) return say('enter', field, { ...told, obstacle: 'too_long' });
    say('enter', field, { ...told, text });
  }, true);

  addEventListener('change', (event) => {
    const input = originOf(event);
    if (!event.isTrusted || !(input instanceof HTMLInputElement) || typeOf(input) !== 'file') return;
    if (input.files.length > 0) say('upload', input, { files: input.files.length });
  }, true);

  addEventListener('drop', (event) => {
    if (!event.isTrusted) return;
    const origin = originOf(event);
    if (isElement(origin) && typeOf(origin) !== 'file') say('drop', origin, { obstacle: 'gesture' });
  }, true);

  addEventListener('keydown', (event) => {
    const { key } = event;
    if (!event.isTrusted) return;
    seeWhatIsHidden();
    if (event.isComposing || event.keyCode === 229) return;
    if (MODIFIERS.includes(key) || key === 'Dead' || key === 'Unidentified') return;
    const origin = originOf(event);
    if (within(event, 'select') && (key !== 'Tab' || steps.menu !== null)) return;
    const isShortcut = event.ctrlKey || event.metaKey;
    if (isShortcut && !event.altKey && EDITS.includes(key.toLowerCase())) return;
    const field = fieldOf(event);
    if (field) {
      const isLine = nameOf(field) === 'input';
      const moves = isLine ? ['ArrowUp', 'ArrowDown'] : [];
      if (!isTyped(field) && key !== 'Tab') return;
      const isTold = ['Enter', 'Escape', 'Tab', ...moves].includes(key);
      if (!isTold && !(isShortcut && key.length === 1)) return;
    }
    const mods = [['Control', event.ctrlKey], ['Alt', event.altKey], ['Shift', event.shiftKey],
      ['Meta', event.metaKey]].filter(([, isHeld]) => isHeld).map(([name]) => name);
    const isAtPage = origin === document.body || origin === document.documentElement;
    say('press', isAtPage ? null : field ?? origin, {
      key: [...mods, NAMES[key] ?? key].join('+'),
    });
  }, true);

  steps.chose = (select, option, place) =>
    say('choose', select, { option: tidy(option.label), choice: place, is_unchanged: option.selected });
