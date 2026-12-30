(() => {
  'use strict';

  const $ = (id) => document.getElementById(id);
  const ui = {
    connection: $('connection'), connectionText: $('connection-text'), accessBadge: $('access-badge'), modelBadge: $('model-badge'),
    contextDetails: $('context-details'), contextSummary: $('context-summary'), contextLabel: $('context-label'),
    contextExplanation: $('context-explanation'), workspaceSource: $('workspace-source'), sourceDescription: $('source-description'),
    networkBadge: $('network-badge'), mobileNetworkBadge: $('mobile-network-badge'), networkDescription: $('network-description'),
    commandDetailsDescription: $('command-details-description'),
    copyLink: $('copy-link'), workspace: $('workspace'), chatScroll: $('chat-scroll'),
    chatEmpty: $('chat-empty'), messageList: $('message-list'), chatError: $('chat-error'),
    workingRow: $('working-row'), workingText: $('working-text'), form: $('composer-form'),
    prompt: $('prompt'), send: $('send-button'), stop: $('stop-button'),
    tabChat: $('tab-chat'), tabFiles: $('tab-files'), tabFileCount: $('tab-file-count'),
    fileCount: $('file-count'), fileMeta: $('file-meta'), fileSelect: $('file-select'),
    modePreview: $('mode-preview'), modeSource: $('mode-source'),
    viewportSwitch: $('viewport-switch'), viewportDesktop: $('viewport-desktop'), viewportPhone: $('viewport-phone'),
    refresh: $('refresh-file'), download: $('download-file'), expand: $('expand-file'),
    fileEmpty: $('file-empty'), viewerShell: $('viewer-shell'), viewerStage: $('viewer-stage'), toast: $('toast')
  };

  let state = null;
  const renderedMessages = [];
  const commandRows = new Map();
  const openedCommands = new Set();
  let fileListSignature = '';
  let selectedFileId = null;
  let selectionPinned = false;
  let viewMode = 'preview';
  let viewport = 'desktop';
  let viewerKey = null;
  let sourceController = null;
  let refreshCount = 0;
  let actionPending = false;
  let actionError = '';
  let networkOffline = false;
  let toastTimer = null;

  function icon(name) {
    const svg = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    svg.classList.add('icon');
    svg.setAttribute('aria-hidden', 'true');
    const use = document.createElementNS('http://www.w3.org/2000/svg', 'use');
    use.setAttribute('href', '#i-' + name);
    svg.append(use);
    return svg;
  }

  function showToast(text) {
    ui.toast.textContent = text;
    ui.toast.hidden = false;
    clearTimeout(toastTimer);
    toastTimer = setTimeout(() => { ui.toast.hidden = true; }, 3300);
  }

  function setConnection(phase, text) {
    ui.connection.dataset.phase = phase;
    ui.connectionText.textContent = text;
  }

  function updateWorkspaceContext(next) {
    const isBranch = next.context === 'fork';
    const contextLabel = isBranch ? 'Session branch' : next.context === 'new' ? 'New session' : 'Workspace';
    const contextExplanation = isBranch ?
      'Codex uses the saved history. New messages go to a separate branch and leave the original session unchanged.' :
      next.context === 'new' ?
        'This conversation started fresh, without saved session history.' :
        'Workspace context is unavailable.';
    ui.contextLabel.textContent = contextLabel;
    ui.contextSummary.title = contextExplanation;
    ui.contextExplanation.textContent = contextExplanation;

    const sources = {
      session: ['Session folder', 'Codex uses the folder recorded with the saved session.'],
      override: ['Chosen folder', 'Codex uses the folder selected when this workspace was opened.'],
      current: ['Current folder', 'Codex uses the host’s current folder.']
    };
    const source = sources[next.workspaceSource];
    ui.workspaceSource.hidden = !source;
    ui.workspaceSource.textContent = source ? source[0] : '';
    ui.workspaceSource.title = source ? source[1] : '';
    ui.sourceDescription.textContent = source ? source[1] : 'Project folder information is unavailable.';

    const networkKnown = typeof next.network === 'boolean';
    const networkLabel = next.network ? 'Network on' : 'Network off';
    const networkDetail = next.network ?
      'Codebridge allows Codex commands to use the network. Host and network restrictions still apply.' :
      'Codebridge requests a sandbox with network access disabled for Codex commands.';
    for (const badge of [ui.networkBadge, ui.mobileNetworkBadge]) {
      badge.hidden = !networkKnown;
      badge.textContent = networkKnown ? networkLabel : '';
      badge.title = networkKnown ? networkDetail : '';
      badge.dataset.mode = next.network ? 'on' : 'off';
    }
    ui.networkDescription.textContent = networkKnown ? networkDetail : 'Command network information is unavailable.';
    const detailLabels = {
      off: 'Off. Command activity is not shown in this chat.',
      commands: 'Command lines, timing and exit status are visible. The host hides terminal output.',
      full: 'Command lines, timing, exit status and captured terminal output are visible.'
    };
    ui.commandDetailsDescription.textContent = detailLabels[next.commandDetails] || 'Command visibility is unavailable.';
  }

  function adjustPromptHeight() {
    ui.prompt.style.height = 'auto';
    ui.prompt.style.height = Math.min(ui.prompt.scrollHeight, 190) + 'px';
  }

  function updateComposer() {
    // The workspace setting controls disk edits. Both modes support sending
    // prompts and generating files for the browser preview.
    const online = !!state && state.phase !== 'offline' && !networkOffline;
    const busy = actionPending || (state && ['running', 'stopping'].includes(state.phase));
    ui.prompt.disabled = !online;
    ui.prompt.placeholder = !state ? 'Connecting to workspace…' :
      networkOffline || state.phase === 'offline' ? 'Workspace is offline' :
      'Ask Codex to build or change something…';
    ui.send.disabled = !online || busy || !ui.prompt.value.trim();
    ui.stop.hidden = !online || !(state && ['running', 'stopping'].includes(state.phase));
    ui.stop.disabled = actionPending || (state && state.phase === 'stopping');
    for (const example of ui.chatEmpty.querySelectorAll('[data-example]')) {
      example.disabled = !online;
    }
  }

  function createMessage(message) {
    const role = message.role === 'user' ? 'user' : 'assistant';
    const article = document.createElement('article');
    article.className = 'message ' + role;
    article.setAttribute('aria-label', role === 'user' ? 'User message' : 'Codex message');
    const avatar = document.createElement('span');
    avatar.className = 'message-avatar';
    avatar.setAttribute('aria-hidden', 'true');
    if (role === 'assistant') avatar.append(icon('spark'));
    else avatar.textContent = 'U';
    const main = document.createElement('div');
    main.className = 'message-main';
    if (role === 'assistant') {
      const label = document.createElement('div');
      label.className = 'message-label';
      label.textContent = 'Codex';
      main.append(label);
    }
    const body = document.createElement('div');
    body.className = 'message-body';
    main.append(body);
    article.append(avatar, main);
    updateMessageBody(article, message);
    return article;
  }

  function updateMessageBody(article, message) {
    const body = article.querySelector('.message-body');
    if (message.role === 'assistant' && typeof message.html === 'string') {
      // The server supplies sanitized Markdown HTML only for completed assistant messages.
      body.innerHTML = message.html;
      if (message.attachments?.length) showAttachments(body, message);
      article.classList.remove('is-plain');
    } else {
      body.textContent = typeof message.text === 'string' ? message.text : '';
      article.classList.toggle('is-plain', message.role === 'assistant');
    }
  }

  function showAttachments(body, message) {
    const blocks = body.querySelectorAll('pre');
    const linkedCards = new Set();
    const hasLinkedFile = message.attachments.some((attachment) => attachment.link === true);
    const attachments = [...message.attachments].sort((left, right) => Number(left.link === true) - Number(right.link === true));
    for (const attachment of attachments) {
      const file = state.files.find((item) => item.id === attachment.id);
      if (attachment.link === true) {
        const expectedPath = '/s/' + encodeURIComponent(attachment.id) + '/download';
        const links = [...body.querySelectorAll('a[href]')].filter((anchor) => {
          try {
            const url = new URL(anchor.getAttribute('href'), location.href);
            return url.origin === location.origin && !url.username && !url.password && url.pathname === expectedPath;
          } catch { return false; }
        });
        const downloadUrl = file && fileEndpoint(file, 'download');
        for (const anchor of links) {
          if (downloadUrl) {
            anchor.href = downloadUrl;
            anchor.download = file.name;
            anchor.rel = 'noreferrer';
            anchor.referrerPolicy = 'no-referrer';
            anchor.classList.add('linked-download');
          } else {
            anchor.removeAttribute('href');
            anchor.classList.add('linked-download-unavailable');
            anchor.setAttribute('aria-disabled', 'true');
            anchor.setAttribute('aria-label', anchor.textContent + ', file unavailable');
          }
        }
        if (downloadUrl && !linkedCards.has(file.id)) {
          linkedCards.add(file.id);
          const card = document.createElement('div');
          card.className = 'attachment attachment-link';
          const open = document.createElement('button');
          open.type = 'button';
          open.className = 'attachment-open';
          open.title = 'Open latest version of ' + file.name + ' in Files';
          open.setAttribute('aria-label', open.title);
          const label = document.createElement('span');
          label.textContent = file.name;
          const action = document.createElement('small');
          action.className = 'attachment-open-action';
          action.textContent = 'Open in Files';
          open.append(icon('files'), label, action, icon('eye'));
          open.addEventListener('click', () => {
            chooseFile(file.id, 'preview');
            setMobileView('files');
            ui.fileSelect.focus({ preventScroll: true });
          });
          card.append(open);
          body.append(card);
        }
        continue;
      }
      if (!file) continue;
      let original = blocks[attachment.block];
      if (attachment.block === null) {
        // An entire raw HTML reply is one file. Always show its source as text.
        original = document.createElement('pre');
        original.textContent = message.text;
        if (hasLinkedFile) body.append(original);
        else body.replaceChildren(original);
      }
      if (!original) continue;
      const card = document.createElement('div');
      card.className = 'attachment';
      const open = document.createElement('button');
      open.type = 'button';
      open.className = 'attachment-open';
      open.title = 'Open latest version of ' + file.name;
      const label = document.createElement('span');
      label.textContent = file.name;
      open.append(icon('files'), label, icon('eye'));
      open.addEventListener('click', () => {
        chooseFile(file.id, 'preview');
        setMobileView('files');
        ui.fileSelect.focus({ preventScroll: true });
      });
      const details = document.createElement('details');
      const summary = document.createElement('summary');
      summary.textContent = 'Code in this reply';
      original.replaceWith(card);
      details.append(summary, original);
      card.append(open, details);
    }
  }

  function updateMessages(messages) {
    const nearBottom = ui.chatScroll.scrollHeight - ui.chatScroll.scrollTop - ui.chatScroll.clientHeight < 110;
    ui.chatEmpty.hidden = messages.length > 0;

    for (let i = 0; i < messages.length; i++) {
      const message = messages[i];
      if (!message || !['user', 'assistant'].includes(message.role)) continue;
      const attachments = JSON.stringify((message.attachments || []).map((attachment) => [
        attachment.id, attachment.block, attachment.link === true,
        state.files.find((file) => file.id === attachment.id)?.name || null
      ]));
      const previous = renderedMessages[i];
      if (!previous || previous.role !== message.role) {
        const node = createMessage(message);
        const oldNode = ui.messageList.children[i];
        if (oldNode) oldNode.replaceWith(node);
        else ui.messageList.append(node);
        renderedMessages[i] = { role: message.role, text: message.text, html: message.html, attachments, node };
      } else if (previous.text !== message.text || previous.html !== message.html || previous.attachments !== attachments) {
        updateMessageBody(previous.node, message);
        previous.text = message.text;
        previous.html = message.html;
        previous.attachments = attachments;
      }
    }
    while (ui.messageList.children.length > messages.length) ui.messageList.lastElementChild.remove();
    renderedMessages.length = messages.length;
    if (nearBottom) ui.chatScroll.scrollTop = ui.chatScroll.scrollHeight;
  }

  function formatDuration(milliseconds, running) {
    if (!Number.isFinite(milliseconds)) return '';
    if (!running && milliseconds < 1000) return milliseconds + ' ms';
    const seconds = Math.max(0, milliseconds) / 1000;
    if (seconds < 10) return seconds.toFixed(1) + 's';
    if (seconds < 60) return Math.floor(seconds) + 's';
    const minutes = Math.floor(seconds / 60);
    if (minutes < 60) return minutes + 'm ' + Math.floor(seconds % 60) + 's';
    return Math.floor(minutes / 60) + 'h ' + (minutes % 60) + 'm';
  }

  function commandStatus(command) {
    const exit = Number.isInteger(command.exitCode) ? ' · exit ' + command.exitCode : '';
    if (command.issue === 'sandboxDenied') return 'Blocked' + exit;
    if (command.issue === 'readOnlyFilesystem') return 'Read-only' + exit;
    switch (command.status) {
      case 'running': return 'Running';
      case 'completed': return Number.isInteger(command.exitCode) ? 'Exit ' + command.exitCode : 'Completed';
      case 'failed': return 'Failed' + exit;
      case 'declined': return 'Declined';
      case 'interrupted': return 'Stopped';
      default: return 'Disconnected';
    }
  }

  function updateCommandTime(row) {
    const command = row.data;
    if (!command) return;
    const elapsed = command.status === 'running' ? Date.now() - command.startedAt : command.durationMs;
    const duration = formatDuration(elapsed, command.status === 'running');
    const status = commandStatus(command) + (duration ? ' · ' + duration : '');
    if (row.meta.textContent !== status) row.meta.textContent = status;
  }

  function updateCommandDetail(row) {
    if (!row.element.open || !row.data) return;
    const command = row.data;
    if (row.full.textContent !== command.command) row.full.textContent = command.command;
    row.fullLabel.textContent = command.commandTruncated ? 'Command (truncated)' : 'Command';
    const cwd = typeof command.cwd === 'string' ? command.cwd : 'Not reported';
    if (row.cwd.textContent !== cwd) row.cwd.textContent = cwd;

    let output;
    if (row.mode === 'commands') output = 'Output hidden by host.';
    else if (typeof command.output === 'string' && command.output.length) output = command.output;
    else output = command.status === 'running' ? 'Waiting for output…' : 'No output captured.';
    row.output.classList.toggle('is-note', row.mode !== 'full' || !command.output);
    row.copyOutput.hidden = row.mode !== 'full' || !command.output;
    if (row.output.textContent !== output) {
      const atBottom = row.output.scrollHeight - row.output.scrollTop - row.output.clientHeight < 35;
      const scrollTop = row.output.scrollTop;
      row.output.textContent = output;
      row.output.scrollTop = atBottom ? row.output.scrollHeight : scrollTop;
    }
    row.truncated.hidden = row.mode !== 'full' || !command.truncated;
    let notice = '';
    if (command.issue === 'readOnlyFilesystem') {
      notice = 'A write failed on a read-only filesystem. Even a query can try to update configuration or file permissions.';
    } else if (command.issue === 'sandboxDenied') {
      notice = 'Codex reported a sandbox denial. Earlier steps in the command may have run.';
    } else if (command.status === 'declined') {
      notice = 'This command was declined. The shared chat cannot approve extra permissions.';
    }
    if (command.issue) {
      notice += state.access === 'Workspace write'
        ? ' Only the project folder is writable. Network access does not change file permissions.'
        : ' The host has set this workspace to read-only.';
    }
    row.notice.textContent = notice;
    row.notice.hidden = !notice;
    const labels = [];
    const displayed = command.command + '\n' + output;
    if (displayed.includes('[home]')) labels.push('[home] is the host’s home folder.');
    if (displayed.includes('[project]')) labels.push('[project] is this chat’s project folder.');
    row.paths.textContent = labels.join(' ');
    row.paths.hidden = !labels.length;
  }

  function commandSection(title, text) {
    const section = document.createElement('div');
    section.className = 'command-detail-label';
    const label = document.createElement('span');
    label.textContent = title;
    const copy = document.createElement('button');
    copy.type = 'button';
    copy.className = 'command-copy';
    copy.setAttribute('aria-label', 'Copy displayed ' + title.toLowerCase());
    copy.append(icon('copy'), 'Copy');
    copy.addEventListener('click', async () => {
      const copied = await copyText(text.textContent);
      showToast(copied ? title + ' copied' : 'Copy unavailable. Select the text to copy it.');
    });
    section.append(label, copy);
    return { section, label, copy };
  }

  function createCommandRow(id) {
    const element = document.createElement('details');
    element.className = 'command-entry';
    element.dataset.commandId = String(id);
    const summary = document.createElement('summary');
    summary.className = 'command-summary';
    const mark = document.createElement('span');
    mark.className = 'command-status-mark';
    mark.setAttribute('aria-hidden', 'true');
    const preview = document.createElement('code');
    preview.className = 'command-preview';
    const meta = document.createElement('span');
    meta.className = 'command-meta';
    const chevron = icon('chevron');
    chevron.classList.add('command-chevron');
    summary.append(mark, preview, meta, chevron);

    const detail = document.createElement('div');
    detail.className = 'command-detail';
    const notice = document.createElement('p');
    notice.className = 'command-notice';
    notice.hidden = true;
    const full = document.createElement('pre');
    full.className = 'command-full';
    const commandSectionHeader = commandSection('Command', full);
    const cwdLine = document.createElement('div');
    cwdLine.className = 'command-cwd';
    const cwdLabel = document.createElement('span');
    cwdLabel.textContent = 'Folder';
    const cwd = document.createElement('code');
    cwdLine.append(cwdLabel, cwd);
    const output = document.createElement('pre');
    output.className = 'command-output';
    const outputSectionHeader = commandSection('Output', output);
    const truncated = document.createElement('p');
    truncated.className = 'command-truncated';
    truncated.textContent = 'Output truncated by host.';
    truncated.hidden = true;
    const paths = document.createElement('p');
    paths.className = 'command-paths';
    paths.hidden = true;
    detail.append(notice, commandSectionHeader.section, full, cwdLine, outputSectionHeader.section, output, truncated, paths);
    element.append(summary, detail);

    const row = {
      element, preview, meta, full, cwd, output, truncated, notice, paths, data: null, mode: 'off',
      fullLabel: commandSectionHeader.label, copyOutput: outputSectionHeader.copy
    };
    element.addEventListener('toggle', () => {
      if (element.open) {
        const justOpened = !openedCommands.has(id);
        openedCommands.add(id);
        updateCommandDetail(row);
        if (justOpened) element.scrollIntoView({ block: 'nearest', inline: 'nearest' });
      } else {
        openedCommands.delete(id);
        output.textContent = '';
      }
    });
    if (openedCommands.has(id)) element.open = true;
    return row;
  }

  function updateCommandRow(row, command, mode) {
    if (row.data === command && row.mode === mode) return;
    row.data = command;
    row.mode = mode;
    row.element.dataset.status = command.status;
    // Keep the shell wrapper in the expanded command and in copied text.
    const short = command.command.replace(/\s+/g, ' ').trim()
      .replace(/^(?:\/(?:[\w.-]+\/)+)?(?:ba|z|da|k)?sh -l?c (['"])(.*)\1$/, '$2');
    const preview = short.length > 160 ? short.slice(0, 157) + '…' : short || '(empty command)';
    if (row.preview.textContent !== preview) row.preview.textContent = preview;
    updateCommandTime(row);
    updateCommandDetail(row);
  }

  function updateCommandGroups(messages, commands, mode) {
    if ((!commands.length || mode === 'off') && commandRows.size === 0) return;
    const scrollBox = ui.chatScroll.getBoundingClientRect();
    const nearBottom = ui.chatScroll.scrollHeight - ui.chatScroll.scrollTop - ui.chatScroll.clientHeight < 110;
    const anchor = nearBottom ? null : [...ui.messageList.children].find((node) => node.getBoundingClientRect().bottom > scrollBox.top + 2);
    const anchorTop = anchor ? anchor.getBoundingClientRect().top : 0;
    const visibleIds = new Set();
    const groups = new Map();
    if (mode !== 'off' && Array.isArray(commands)) {
      const recent = commands.slice(-100).filter((command) =>
        command && typeof command === 'object' && Number.isSafeInteger(command.id) && command.id > 0 &&
        Number.isInteger(command.messageIndex) && command.messageIndex >= 0 &&
        typeof command.command === 'string' &&
        ['running', 'completed', 'failed', 'declined', 'interrupted', 'disconnected'].includes(command.status));
      recent.sort((left, right) => left.id - right.id);
      for (const command of recent) {
        if (messages[command.messageIndex]?.role !== 'user') continue;
        if (!groups.has(command.messageIndex)) groups.set(command.messageIndex, []);
        groups.get(command.messageIndex).push(command);
      }
    }

    for (let i = 0; i < renderedMessages.length; i++) {
      const message = renderedMessages[i];
      if (!message || message.role !== 'user') continue;
      const items = groups.get(i) || [];
      const main = message.node.querySelector('.message-main');
      let group = main.querySelector('.command-group');
      message.node.classList.toggle('has-commands', items.length > 0);
      if (!items.length) {
        if (group) group.remove();
        continue;
      }
      if (!group) {
        group = document.createElement('div');
        group.className = 'command-group';
        group.setAttribute('role', 'group');
        group.setAttribute('aria-label', 'Commands for this message');
        group.setAttribute('aria-live', 'off');
        const label = document.createElement('div');
        label.className = 'command-group-label';
        const list = document.createElement('div');
        list.className = 'command-list';
        group.append(label, list);
        main.append(group);
      }
      group.firstElementChild.textContent = items.length + (items.length === 1 ? ' command' : ' commands');
      group.classList.toggle('is-long', items.length > 5);
      const list = group.lastElementChild;
      const followLatest = list.scrollHeight - list.scrollTop - list.clientHeight < 35;
      items.forEach((command, position) => {
        let row = commandRows.get(command.id);
        if (!row) {
          row = createCommandRow(command.id);
          commandRows.set(command.id, row);
        }
        updateCommandRow(row, command, mode);
        if (list.children[position] !== row.element) list.insertBefore(row.element, list.children[position] || null);
        visibleIds.add(command.id);
      });
      while (list.children.length > items.length) list.lastElementChild.remove();
      if (followLatest && group.classList.contains('is-long')) list.scrollTop = list.scrollHeight;
    }
    for (const [id, row] of commandRows) {
      if (!visibleIds.has(id)) {
        if (row.element.open) openedCommands.add(id);
        row.element.remove();
        commandRows.delete(id);
      }
    }
    const loggedIds = new Set(Array.isArray(commands) ? commands.map((command) => command?.id) : []);
    for (const id of openedCommands) if (!loggedIds.has(id)) openedCommands.delete(id);
    if (nearBottom) ui.chatScroll.scrollTop = ui.chatScroll.scrollHeight;
    else if (anchor?.isConnected) ui.chatScroll.scrollTop += anchor.getBoundingClientRect().top - anchorTop;
  }

  setInterval(() => {
    for (const row of commandRows.values()) {
      if (row.data?.status === 'running') updateCommandTime(row);
    }
  }, 1000);

  function setActiveButton(button, active) {
    button.classList.toggle('is-active', active);
    button.setAttribute('aria-pressed', String(active));
  }

  function setMobileView(next) {
    ui.workspace.dataset.mobileView = next;
    ui.tabChat.classList.toggle('is-active', next === 'chat');
    ui.tabFiles.classList.toggle('is-active', next === 'files');
    ui.tabChat.setAttribute('aria-pressed', String(next === 'chat'));
    ui.tabFiles.setAttribute('aria-pressed', String(next === 'files'));
  }

  function fileEndpoint(file, route) {
    try {
      const url = new URL(file.url, location.href);
      if (url.origin !== location.origin || url.username || url.password || !url.pathname.startsWith('/s/')) return null;
      url.pathname = url.pathname.replace(/\/$/, '') + '/' + route;
      url.search = '';
      url.hash = '';
      url.searchParams.set('v', String(file.version));
      return url.href;
    } catch {
      return null;
    }
  }

  function showViewerMessage(text) {
    const box = document.createElement('div');
    box.className = 'viewer-message';
    const paragraph = document.createElement('p');
    paragraph.textContent = text;
    box.append(paragraph);
    ui.viewerStage.replaceChildren(box);
  }

  function renderJson(pre, text) {
    // Color the original tokens without parsing numbers through JavaScript's
    // floating-point representation. Bound the number of DOM nodes for big files.
    if (text.length > 256 * 1024) { pre.textContent = text; return; }
    const fragment = document.createDocumentFragment();
    const tokens = /"(?:[^"\\]|\\.)*"(\s*:)?|-?\d+(?:\.\d+)?(?:[eE][+-]?\d+)?|true|false|null|[\s{}[\],:]+/y;
    while (tokens.lastIndex < text.length) {
      const match = tokens.exec(text);
      if (!match || fragment.childNodes.length >= 8000) { pre.textContent = text; return; }
      if (/^[\s{}[\],:]/.test(match[0])) {
        fragment.append(match[0]);
        continue;
      }
      const token = document.createElement('span');
      token.textContent = match[0];
      token.className = match[1] ? 'json-key' : match[0][0] === '"' ? 'json-string' : 'json-value';
      fragment.append(token);
    }
    pre.replaceChildren(fragment);
  }

  function renderViewer(file, force = false) {
    ui.fileEmpty.hidden = !!file;
    ui.viewerShell.hidden = !file;
    if (!file) {
      if (sourceController) sourceController.abort();
      sourceController = null;
      ui.viewerStage.replaceChildren();
      viewerKey = null;
      return;
    }

    const key = JSON.stringify([file.id, file.version, file.kind, file.url, viewMode, refreshCount]);
    ui.viewerShell.classList.toggle('is-phone', viewport === 'phone' && viewMode === 'preview');
    if (!force && viewerKey === key) return;
    viewerKey = key;
    if (sourceController) sourceController.abort();
    sourceController = null;
    ui.viewerStage.replaceChildren();

    const jsonPreview = viewMode === 'preview' && file.kind === 'text' && /\.json$/i.test(file.name);
    if (viewMode === 'source' || jsonPreview) {
      const url = fileEndpoint(file, 'source');
      if (!url) { showViewerMessage('This file is unavailable.'); return; }
      const pre = document.createElement('pre');
      pre.className = jsonPreview ? 'viewer-source viewer-json' : 'viewer-source';
      pre.textContent = jsonPreview ? 'Loading JSON…' : 'Loading source…';
      ui.viewerStage.append(pre);
      const controller = new AbortController();
      sourceController = controller;
      fetch(url, { signal: controller.signal, cache: 'no-store', credentials: 'same-origin', referrerPolicy: 'no-referrer' })
        .then(async (response) => {
          if (!response.ok) throw new Error('Could not load source (' + response.status + ').');
          return response.text();
        })
        .then((text) => {
          if (controller.signal.aborted || viewerKey !== key) return;
          if (jsonPreview) renderJson(pre, text);
          else pre.textContent = text;
        })
        .catch((error) => { if (!controller.signal.aborted && viewerKey === key) showViewerMessage(error.message || 'Could not load source.'); });
      return;
    }

    if (file.kind === 'download') {
      showViewerMessage('This file is ready to download. Use the download button above to save it.');
      return;
    }
    const url = fileEndpoint(file, 'preview');
    if (!url) { showViewerMessage('This file is unavailable.'); return; }
    if (file.kind === 'image') {
      const image = document.createElement('img');
      image.className = 'viewer-image';
      image.alt = file.name || 'Generated image';
      image.referrerPolicy = 'no-referrer';
      image.src = url;
      ui.viewerStage.append(image);
      return;
    }
    const frame = document.createElement('iframe');
    frame.className = 'viewer-frame';
    frame.title = 'Preview of ' + (file.name || 'generated file');
    frame.setAttribute('sandbox', 'allow-scripts');
    frame.referrerPolicy = 'no-referrer';
    frame.src = url;
    ui.viewerStage.append(frame);
  }

  function updateFileControls(file, files) {
    const fileCount = files.length;
    ui.fileCount.hidden = fileCount === 0;
    ui.tabFileCount.hidden = fileCount === 0;
    ui.fileCount.textContent = String(fileCount);
    ui.tabFileCount.textContent = String(fileCount);
    ui.fileMeta.textContent = file ? formatSize(file.size) : '';

    const signature = files.map((item) => [item.id, item.name, item.kind].join('\u0000')).join('\u0001');
    if (signature !== fileListSignature) {
      fileListSignature = signature;
      ui.fileSelect.replaceChildren();
      if (files.length) {
        for (const item of files) {
          const option = document.createElement('option');
          option.value = item.id;
          const duplicate = files.some((other) => other.id !== item.id && other.name === item.name);
          option.textContent = duplicate ? item.name + (item.origin === 'answer' ? ' (chat)' : ' (project)') : item.name;
          ui.fileSelect.append(option);
        }
      } else {
        const option = document.createElement('option');
        option.textContent = 'No files yet';
        ui.fileSelect.append(option);
      }
    }
    ui.fileSelect.disabled = !files.length;
    ui.fileSelect.title = file ? file.name : '';
    if (file) ui.fileSelect.value = file.id;

    const textual = !!file && ['html', 'markdown', 'text'].includes(file.kind);
    const htmlPreview = !!file && file.kind === 'html';
    ui.modeSource.hidden = !!file && !textual;
    ui.modeSource.disabled = !textual;
    ui.modePreview.disabled = !file;
    ui.viewportSwitch.hidden = !htmlPreview || viewMode !== 'preview';
    ui.refresh.disabled = !file || file.kind === 'download';
    ui.download.disabled = !file;
    setActiveButton(ui.modePreview, viewMode === 'preview');
    setActiveButton(ui.modeSource, viewMode === 'source');
    setActiveButton(ui.viewportDesktop, viewport === 'desktop');
    setActiveButton(ui.viewportPhone, viewport === 'phone');
  }

  function formatSize(size) {
    if (!Number.isFinite(size) || size < 0) return '';
    if (size < 1024) return size + ' B';
    if (size < 1024 * 1024) return (size / 1024).toFixed(size < 10240 ? 1 : 0) + ' KB';
    return (size / (1024 * 1024)).toFixed(1) + ' MB';
  }

  function newestAttachment(messages, previousMessages, files, previousFiles) {
    const available = new Set(files.map((file) => file.id));
    const previouslyAvailable = new Set((previousFiles || []).map((file) => file.id));
    let newest = null;
    messages.forEach((message, index) => {
      if (message.role !== 'assistant' || !message.attachments?.length) return;
      const oldLinks = new Set((previousMessages?.[index]?.attachments || [])
        .filter((attachment) => attachment.link === true)
        .map((attachment) => attachment.id));
      for (const attachment of message.attachments) {
        if (!available.has(attachment.id)) continue;
        // On reload prefer the most recent reply, including browser-only files.
        // A newly completed download link can select its file once mid-chat.
        if (!previousMessages || (attachment.link === true &&
            (!oldLinks.has(attachment.id) || !previouslyAvailable.has(attachment.id)))) {
          newest = attachment.id;
        }
      }
    });
    return newest;
  }

  function updateFiles(files, previousFiles, preferredFileId) {
    const oldVersions = new Map(previousFiles.map((file) => [file.id, file.version]));
    const changed = files.filter((file) => oldVersions.get(file.id) !== file.version);
    if (preferredFileId) {
      selectedFileId = preferredFileId;
      selectionPinned = false;
      viewMode = 'preview';
    } else if (!files.some((file) => file.id === selectedFileId)) {
      selectedFileId = files.length ? files[files.length - 1].id : null;
      selectionPinned = false;
    } else if (!selectionPinned && changed.length) {
      selectedFileId = changed[changed.length - 1].id;
    }
    const file = files.find((item) => item.id === selectedFileId) || null;
    if (file && !['html', 'markdown', 'text'].includes(file.kind) && viewMode === 'source') viewMode = 'preview';
    updateFileControls(file, files);
    renderViewer(file);
  }

  function applyState(next) {
    const previous = state;
    if (Number.isInteger(next.offset) && previous) {
      if (next.offset < 0 || next.offset > previous.messages.length || !Array.isArray(next.messages)) throw new Error('Incomplete state update');
      next.messages = previous.messages.slice(0, next.offset).concat(next.messages);
    }
    if (!Array.isArray(next.messages) || !Array.isArray(next.files)) throw new Error('Invalid state response');
    if (Array.isArray(next.commandUpdates)) {
      if (!previous || !Number.isSafeInteger(next.firstCommandId)) throw new Error('Incomplete state update');
      const rows = new Map(previous.commands
        .filter((row) => row.id >= next.firstCommandId)
        .map((row) => [row.id, row]));
      for (const row of next.commandUpdates) rows.set(row.id, row);
      next.commands = [...rows.values()];
    } else if (!Array.isArray(next.commands)) next.commands = previous?.commands || [];
    if (!['off', 'commands', 'full'].includes(next.commandDetails)) next.commandDetails = previous?.commandDetails || 'off';
    const preferredFileId = newestAttachment(next.messages, previous?.messages, next.files, previous?.files);
    state = next;
    const phaseLabel = { idle: 'Ready', running: 'Working', stopping: 'Stopping', offline: 'Offline' };
    setConnection(next.phase || 'idle', next.status || phaseLabel[next.phase] || 'Connected');
    updateWorkspaceContext(next);
    ui.accessBadge.hidden = !next.access;
    const editable = next.access === 'Workspace write';
    ui.accessBadge.textContent = editable ? 'Project edits on' : 'Project edits off';
    ui.accessBadge.dataset.mode = editable ? 'write' : 'read-only';
    ui.accessBadge.title = editable ? 'Codex can edit files in this project.' :
      'Chat, preview and download generated files without editing the project.';
    ui.modelBadge.hidden = !next.model;
    ui.modelBadge.textContent = next.model || '';
    updateMessages(next.messages);
    if (next.commands !== previous?.commands || next.commandDetails !== previous?.commandDetails) {
      updateCommandGroups(next.messages, next.commands, next.commandDetails);
    }
    ui.chatError.hidden = !(next.error || actionError);
    ui.chatError.textContent = actionError || next.error || '';
    ui.workingRow.hidden = !['running', 'stopping'].includes(next.phase);
    ui.workingText.textContent = next.phase === 'stopping' ? 'Stopping Codex…' : (next.status || 'Codex is working…');
    updateComposer();
    updateFiles(next.files, previous ? previous.files : [], preferredFileId);
  }

  async function pollState() {
    let failures = 0;
    let forceFull = false;
    while (true) {
      const url = new URL('./state', location.href);
      if (state && !forceFull) {
        url.searchParams.set('after', String(state.revision));
        url.searchParams.set('from', String(Math.max(0, state.messages.length - 1)));
      }
      try {
        const response = await fetch(url, { cache: 'no-store', credentials: 'same-origin', referrerPolicy: 'no-referrer' });
        if (response.status === 204) {
          failures = 0;
          if (networkOffline) {
            networkOffline = false;
            if (state) setConnection(state.phase, state.status || (state.phase === 'offline' ? 'Offline' : 'Ready'));
            updateComposer();
          }
          continue;
        }
        if (!response.ok) throw new Error('State request failed (' + response.status + ')');
        const next = await response.json();
        networkOffline = false;
        applyState(next);
        failures = 0;
        forceFull = false;
      } catch (error) {
        if (error.message === 'Incomplete state update') {
          forceFull = true;
          continue;
        }
        setConnection('offline', 'Reconnecting');
        networkOffline = true;
        forceFull = true;
        updateComposer();
        failures++;
        await new Promise((resolve) => setTimeout(resolve, Math.min(12000, 800 * (2 ** Math.min(failures, 4)))));
      }
    }
  }

  async function postAction(route, body) {
    actionPending = true;
    actionError = '';
    updateComposer();
    try {
      const response = await fetch(new URL(route, location.href), {
        method: 'POST', body, credentials: 'same-origin', referrerPolicy: 'no-referrer',
        headers: { 'Content-Type': 'text/plain; charset=UTF-8', 'X-Codebridge': '1' }
      });
      if (![202, 204].includes(response.status)) {
        const detail = (await response.text()).slice(0, 1000).trim();
        throw new Error(detail || 'Request failed (' + response.status + ').');
      }
      return true;
    } catch (error) {
      actionError = error.message || 'Request failed. Please try again.';
      ui.chatError.hidden = false;
      ui.chatError.textContent = actionError;
      ui.chatScroll.scrollTop = ui.chatScroll.scrollHeight;
      return false;
    } finally {
      actionPending = false;
      updateComposer();
    }
  }

  ui.prompt.addEventListener('input', () => { adjustPromptHeight(); updateComposer(); });
  ui.chatEmpty.addEventListener('click', (event) => {
    const example = event.target.closest('[data-example]');
    if (!example || ui.prompt.disabled) return;
    ui.prompt.value = example.dataset.example;
    ui.prompt.focus();
    adjustPromptHeight();
    updateComposer();
  });
  ui.prompt.addEventListener('keydown', (event) => {
    if (event.key === 'Enter' && !event.shiftKey && !event.isComposing && event.keyCode !== 229) {
      event.preventDefault();
      ui.form.requestSubmit();
    }
  });
  ui.form.addEventListener('submit', async (event) => {
    event.preventDefault();
    if (ui.prompt.disabled || actionPending || (state && ['running', 'stopping'].includes(state.phase))) return;
    const text = ui.prompt.value;
    if (!text.trim()) return;
    if (await postAction('./turn', text)) {
      if (ui.prompt.value === text) {
        ui.prompt.value = '';
        adjustPromptHeight();
        updateComposer();
      }
    }
  });
  ui.stop.addEventListener('click', async () => {
    if (networkOffline || !state || state.phase !== 'running' || actionPending) return;
    await postAction('./stop', '');
  });

  function chooseFile(id, mode) {
    const file = state.files.find((item) => item.id === id);
    if (!file) return;
    selectedFileId = id;
    selectionPinned = true;
    viewMode = ['html', 'markdown', 'text'].includes(file.kind) ? mode : 'preview';
    updateFileControls(file, state.files);
    renderViewer(file);
  }
  ui.fileSelect.addEventListener('change', () => chooseFile(ui.fileSelect.value, viewMode));
  ui.modePreview.addEventListener('click', () => {
    if (viewMode === 'preview') return;
    viewMode = 'preview';
    const file = state && state.files.find((item) => item.id === selectedFileId);
    if (state) { updateFileControls(file, state.files); renderViewer(file); }
  });
  ui.modeSource.addEventListener('click', () => {
    const file = state && state.files.find((item) => item.id === selectedFileId);
    if (!file || !['html', 'markdown', 'text'].includes(file.kind) || viewMode === 'source') return;
    viewMode = 'source';
    updateFileControls(file, state.files);
    renderViewer(file);
  });
  ui.viewportDesktop.addEventListener('click', () => { viewport = 'desktop'; ui.viewerShell.classList.remove('is-phone'); setActiveButton(ui.viewportDesktop, true); setActiveButton(ui.viewportPhone, false); });
  ui.viewportPhone.addEventListener('click', () => { viewport = 'phone'; ui.viewerShell.classList.add('is-phone'); setActiveButton(ui.viewportDesktop, false); setActiveButton(ui.viewportPhone, true); });
  ui.refresh.addEventListener('click', () => {
    const file = state && state.files.find((item) => item.id === selectedFileId);
    if (!file) return;
    refreshCount++;
    renderViewer(file, true);
  });
  ui.download.addEventListener('click', () => {
    const file = state && state.files.find((item) => item.id === selectedFileId);
    if (!file) return;
    const href = fileEndpoint(file, 'download');
    if (!href) { showToast('This file is unavailable.'); return; }
    const link = document.createElement('a');
    link.href = href;
    link.download = file.name || 'download';
    link.rel = 'noreferrer';
    document.body.append(link);
    link.click();
    link.remove();
  });
  ui.expand.addEventListener('click', () => {
    const expanded = ui.workspace.classList.toggle('is-expanded');
    ui.expand.setAttribute('aria-pressed', String(expanded));
    ui.expand.title = expanded ? 'Show conversation' : 'Expand files';
    ui.expand.setAttribute('aria-label', ui.expand.title);
    ui.expand.querySelector('use').setAttribute('href', expanded ? '#i-collapse' : '#i-expand');
  });
  async function copyText(text) {
    let copied = false;
    try {
      if (navigator.clipboard && navigator.clipboard.writeText) {
        await navigator.clipboard.writeText(text);
        copied = true;
      }
    } catch { /* Use the fallback below on local HTTP. */ }
    if (!copied) {
      const focused = document.activeElement;
      const input = document.createElement('textarea');
      input.value = text;
      input.setAttribute('readonly', '');
      input.style.position = 'fixed';
      input.style.opacity = '0';
      document.body.append(input);
      input.select();
      try { copied = document.execCommand('copy'); } catch { copied = false; }
      input.remove();
      focused?.focus({ preventScroll: true });
    }
    return copied;
  }
  ui.copyLink.addEventListener('click', async () => {
    const copied = await copyText(location.href);
    showToast(copied ? 'Workspace link copied' : 'Copy unavailable. Use your browser address bar.');
  });
  ui.tabChat.addEventListener('click', () => setMobileView('chat'));
  ui.tabFiles.addEventListener('click', () => setMobileView('files'));
  document.addEventListener('pointerdown', (event) => {
    if (ui.contextDetails.open && !ui.contextDetails.contains(event.target)) ui.contextDetails.open = false;
  });
  ui.contextDetails.addEventListener('keydown', (event) => {
    if (event.key === 'Escape') {
      ui.contextDetails.open = false;
      ui.contextSummary.focus();
    }
  });

  const splitter = $('splitter');
  const panel = $('chat-panel');
  function setPanelWidth(width) {
    const available = ui.workspace.clientWidth;
    const pixels = Math.min(available - 410, Math.max(320, width));
    ui.workspace.style.setProperty('--chat-width', (pixels / available * 100) + '%');
  }
  splitter.addEventListener('pointerdown', (event) => {
    if (event.button !== 0) return;
    splitter.setPointerCapture(event.pointerId);
    ui.workspace.classList.add('resizing');
  });
  splitter.addEventListener('pointermove', (event) => {
    if (splitter.hasPointerCapture(event.pointerId)) {
      setPanelWidth(event.clientX - ui.workspace.getBoundingClientRect().left);
    }
  });
  splitter.addEventListener('lostpointercapture', () => ui.workspace.classList.remove('resizing'));
  splitter.addEventListener('dblclick', () => ui.workspace.style.removeProperty('--chat-width'));
  splitter.addEventListener('keydown', (event) => {
    const steps = {ArrowLeft: -24, ArrowRight: 24, Home: -Infinity, End: Infinity};
    if (!(event.key in steps)) return;
    event.preventDefault();
    setPanelWidth(panel.offsetWidth + steps[event.key]);
  });
  new ResizeObserver(() => {
    if (!splitter.offsetWidth) return;
    const width = ui.workspace.clientWidth;
    splitter.setAttribute('aria-valuemin', Math.round(320 / width * 100));
    splitter.setAttribute('aria-valuemax', Math.round((width - 410) / width * 100));
    splitter.setAttribute('aria-valuenow', Math.round(panel.offsetWidth / width * 100));
  }).observe(panel);

  setMobileView('chat');
  adjustPromptHeight();
  updateComposer();
  pollState();
})();
