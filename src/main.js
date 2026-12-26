/**
 * main.js — Bartleby frontend logic
 *
 * ── Architecture overview ────────────────────────────────────────────────────
 *
 *   JS → Rust : invoke("command_name", args)
 *   Rust → JS : listen("event-name", handler)
 *
 * ── Data flow during a copy ──────────────────────────────────────────────────
 *
 *   1. User clicks "Copy"
 *   2. launchCopy() validates inputs, registers Tauri event listeners
 *   3. invoke("start_copy", args) — Rust starts the background copy thread
 *   4. Rust emits "copy-progress" → progress bar updates
 *   5. Rust emits "copy-log" per file → log panel grows
 *   6. If a prompt is needed, Rust emits "copy-prompt" → showPrompt() modal
 *   7. User responds → invoke("prompt_reply") → Rust unblocks
 *   8. Rust emits "copy-done" → status label shown, button re-enabled
 *
 * ── Why var and not let/const ────────────────────────────────────────────────
 *
 * `var` is used throughout for compatibility with older WebKit versions that
 * Tauri might target on some Linux systems.
 */

// ── Tauri IPC helpers ─────────────────────────────────────────────────────────
function invoke(cmd, args) {
    return window.__TAURI__.core.invoke(cmd, args);
}
function listen(event, handler) {
    return window.__TAURI__.event.listen(event, handler);
}

async function pickFolder() {
    try {
        if (!window.__TAURI__ || !window.__TAURI__.dialog) {
            alert('Folder picker unavailable: the Tauri dialog API did not load.');
            return null;
        }
        var result = await window.__TAURI__.dialog.open({
            directory: true,
            multiple:  false
        });
        return result;
    } catch(e) {
        alert('Folder picker error: ' + e);
        return null;
    }
}

// ── Path display helpers ──────────────────────────────────────────────────────
var homeDir = '';

function shortenPath(p) {
    if (homeDir && p.startsWith(homeDir)) {
        return '~' + p.slice(homeDir.length);
    }
    return p;
}

function expandPath(p) {
    if (homeDir && p.startsWith('~')) {
        return homeDir + p.slice(1);
    }
    return p;
}

// ── Volume info helpers ───────────────────────────────────────────────────────
// Uses SI decimal prefixes and French unit names (Go = giga-octet, To = téra-octet)
// — standard in French-speaking broadcast/film production environments.
function formatBytes(b) {
    if (b <= 0) return '0 B';
    if (b < 1e6)  return (b / 1e3).toFixed(0) + ' KB';
    if (b < 1e9)  return (b / 1e6).toFixed(1) + ' MB';
    if (b < 1e12) return (b / 1e9).toFixed(2) + ' GB';
    return (b / 1e12).toFixed(2) + ' TB';
}

function formatEta(secs) {
    secs = Math.round(secs);
    if (secs < 5)  return '< 5s';
    if (secs < 60) return secs + 's';
    var m = Math.floor(secs / 60);
    var s = secs % 60;
    if (m < 60)    return s ? m + 'm ' + s + 's' : m + 'm';
    var h = Math.floor(m / 60);
    m = m % 60;
    return m ? h + 'h ' + m + 'm' : h + 'h';
}

function escHtml(s) {
    return String(s).replace(/&/g,'&amp;').replace(/</g,'&lt;').replace(/>/g,'&gt;');
}

function createVolInfoEl() {
    var div = document.createElement('div');
    div.className = 'vol-info hidden';
    return div;
}

async function updateVolInfo(el, displayPath) {
    if (!el || !displayPath || !displayPath.trim()) { el && el.classList.add('hidden'); return; }
    var info;
    try { info = await invoke('get_volume_info', { path: expandPath(displayPath.trim()) }); }
    catch(e) { el.classList.add('hidden'); return; }
    if (!info.ok) { el.classList.add('hidden'); return; }

    var used    = info.total_bytes - info.free_bytes;
    var usedPct = info.total_bytes > 0 ? used / info.total_bytes : 0;
    var fillPct = Math.round(usedPct * 100);
    var barCls  = usedPct < 0.6 ? 'vol-bar-green' : (usedPct < 0.8 ? 'vol-bar-orange' : 'vol-bar-red');
    var typeName = [info.media_type, info.label].filter(Boolean).join(' – ') || 'Volume';

    el.innerHTML =
        '<div class="vol-info-row">' +
            '<span class="vol-type-name">' + escHtml(typeName) + '</span>' +
            '<span class="vol-stat">Size ' + formatBytes(info.total_bytes) + '</span>' +
            '<span class="vol-stat">Free ' + formatBytes(info.free_bytes) + '</span>' +
        '</div>' +
        '<div class="vol-bar-track">' +
            '<div class="vol-bar-fill ' + barCls + '" style="width:' + fillPct + '%"></div>' +
        '</div>';
    el.classList.remove('hidden');
}

function makeVolInfoWatcher(inputEl, volInfoEl) {
    var timer = null;
    inputEl.addEventListener('input', function() {
        clearTimeout(timer);
        timer = setTimeout(function() { updateVolInfo(volInfoEl, inputEl.value); }, 450);
    });
}

async function updateSrcInfo(el, displayPath) {
    if (!el || !displayPath || !displayPath.trim()) { el && el.classList.add('hidden'); return; }
    el.innerHTML = '<div class="vol-info-row"><span class="vol-type-name">…</span></div>';
    el.classList.remove('hidden');
    var expandedPath = expandPath(displayPath.trim());
    var info, size;
    try {
        var results = await Promise.all([
            invoke('get_volume_info', { path: expandedPath }),
            invoke('get_source_size', { path: expandedPath })
        ]);
        info = results[0]; size = results[1];
    } catch(e) { el.classList.add('hidden'); return; }
    if (!info.ok && size === 0) { el.classList.add('hidden'); return; }
    var typeName = [info.media_type, info.label].filter(Boolean).join(' – ') || '';
    el.innerHTML =
        '<div class="vol-info-row">' +
            (typeName ? '<span class="vol-type-name">' + escHtml(typeName) + '</span>' : '') +
            '<span class="vol-stat">' + formatBytes(size) + '</span>' +
        '</div>';
    el.classList.remove('hidden');
}

function makeSrcInfoWatcher(inputEl, srcInfoEl) {
    var timer = null;
    inputEl.addEventListener('input', function() {
        clearTimeout(timer);
        timer = setTimeout(function() { updateSrcInfo(srcInfoEl, inputEl.value); }, 450);
    });
}

// ── DOM references ────────────────────────────────────────────────────────────
var jobsContainer = document.getElementById('jobs-container');
var addJobBtn     = document.getElementById('add-job-btn');
var statusLabel   = document.getElementById('status-label');
var logView       = document.getElementById('log-view');
var copyBtn       = document.getElementById('copy-btn');
var pauseBtn      = document.getElementById('pause-btn');
var cancelBtn     = document.getElementById('cancel-btn');
var copyIsPaused  = false;
var userCancelledQueue = false;
var currentJobIndex    = -1;
// Card element of the running job. Captured when the job starts, so progress
// and status never land on another card if the list changes.
var currentJobCard     = null;
var copyJobStartTime   = null;
var menuBtn            = document.getElementById('menu-btn');
var settingsOverlay    = document.getElementById('settings-overlay');
var verifyBtn          = document.getElementById('verify-btn');
if (verifyBtn) {
    verifyBtn.addEventListener('click', function() {
        invoke('open_verifier_window').catch(function(e) { console.error('open_verifier_window:', e); });
    });
}

// ── Job creation defaults ─────────────────────────────────────────────────────
// Loaded from settings on startup. Used to initialise the toggles on new job cards.
// Per-job toggle values are ephemeral (session only); these defaults persist.
var defaultHashAlgo = 'md5';
var defaultGenCsv   = false;
var defaultGenPdf   = false;
var defaultGenHtml  = false;
var defaultGenMhl   = false;

// ── Transport control helpers ─────────────────────────────────────────────────
// True while a copy/queue is running — used to warn on cancel and on app close.
var copyInProgress = false;
function setCopyInProgress(active) {
    copyInProgress = active;
    if (!active) showUpdateBanner();   // an update found during the copy
    setJobsLocked(active);
    refreshEmailButtons();
    copyIsPaused = false;
    copyBtn.classList.toggle('hidden', active);
    pauseBtn.classList.toggle('hidden', !active);
    cancelBtn.classList.toggle('hidden', !active);
    pauseBtn.disabled  = false;
    cancelBtn.disabled = false;
    pauseBtn.innerHTML = '<svg width="18" height="18"><use href="#ico-pause"/></svg>';
    pauseBtn.title     = 'Pause transfer';
}

// Jobs are captured when the queue starts: editing, adding or removing a job
// during the copy would be ignored by the engine, or shift progress / status
// onto the wrong card. Every control of the job list is disabled meanwhile
// (only the ones this function disabled are re-enabled afterwards).
function setJobsLocked(locked) {
    jobsContainer.classList.toggle('jobs-locked', locked);
    var ctrls = Array.prototype.slice.call(
        jobsContainer.querySelectorAll('input, button, select, textarea'));
    ctrls.push(addJobBtn);
    ctrls.forEach(function(el) {
        if (locked) {
            if (!el.disabled) { el.disabled = true; el.setAttribute('data-copy-locked', '1'); }
        } else if (el.getAttribute('data-copy-locked')) {
            el.disabled = false;
            el.removeAttribute('data-copy-locked');
        }
    });
}

// ── Log panel ─────────────────────────────────────────────────────────────────
// `textContent +=` rewrites the whole log for every line (quadratic on jobs of
// thousands of files). Lines are kept in an array (for save_log) and appended
// to the panel as text nodes, batched once per animation frame.
var logLines = [];
var logPending = '';
var logFlushQueued = false;
function appendLog(text) {
    logLines.push(text);
    logPending += text;
    if (!logFlushQueued) {
        logFlushQueued = true;
        requestAnimationFrame(flushLog);
    }
}
function flushLog() {
    logFlushQueued = false;
    if (!logPending) return;
    logView.appendChild(document.createTextNode(logPending));
    logPending = '';
    logView.scrollTop = logView.scrollHeight;
}
function clearLog() {
    logLines = [];
    logPending = '';
    logView.textContent = '';
}

// ── Settings ──────────────────────────────────────────────────────────────────
var currentSettings = null;

async function loadSettings() {
    try {
        currentSettings = await invoke('get_settings');
        refreshEmailButtons();   // the email mode may differ in this project

        // Derive hash algorithm — handle old settings that stored gen_md5/gen_xxh booleans.
        var algo = currentSettings.hash_algo;
        if (!algo) algo = currentSettings.gen_xxh ? 'xxh128' : (currentSettings.gen_md5 ? 'md5' : 'none');
        // ('xxh3' used to be migrated to 'xxh128' here; it is a valid choice
        // again — XXH3-64 — and must be kept as is.)
        defaultHashAlgo = algo;
        defaultGenCsv   = currentSettings.gen_csv  || false;
        defaultGenPdf   = currentSettings.gen_pdf  || false;
        defaultGenHtml  = currentSettings.gen_html || false;
        defaultGenMhl   = currentSettings.gen_mhl  || false;

        // Restore open-destinations toggle (now lives in Report tweaks tab).
        var chkOpenEl = document.getElementById('chk-open');
        if (chkOpenEl) chkOpenEl.checked = currentSettings.open_dest || false;

        // Apply saved window style + colour theme.
        currentSettings.skin = BartlebyAppearance.normalizeSkin(currentSettings.skin);
        if (!currentSettings.custom_themes) currentSettings.custom_themes = [];
        await BartlebyAppearance.apply(currentSettings);
        refreshAppearanceTab();

        var logoEl = document.getElementById('s-logo');
        if (logoEl) logoEl.value = currentSettings.logo_path || '';

    } catch(e) {
        console.error('get_settings:', e);
    }
}

async function persistSettings() {
    refreshEmailButtons();
    try {
        await invoke('save_settings', { newSettings: currentSettings });
    } catch(e) {
        console.error('save_settings:', e);
        // Settings could not be written (read-only or full disk…): say so,
        // otherwise the changes silently vanish at the next launch.
        alert('Settings could not be saved: ' + e);
    }
}

// ── Appearance: window style + colour theme ───────────────────────────────────
//
// Rendering lives in appearance.js (shared with the verifier window). This
// section only wires the Settings → Appearance controls:
//   #ap-skin   window style (adwaita | breeze | macos | windows) → settings.skin
//   #ap-theme  Follow system | Light | Dark | custom themes → settings.theme
//   #ap-bg / #ap-fg / #ap-text / #ap-accent  live colour preview, kept until "Save as…"
//                                 or "Discard changes"
// Choices show at once in this window, but are written (and sent to the verifier
// window) only by the settings' Save button; Cancel puts the previous ones back.

var apPreview = null;   // {bg, fg, text, accent} while the pickers hold unsaved colours
var AP_COLORS = ['bg', 'fg', 'text', 'accent'];   // picker ids: #ap-<key>

function customThemes() {
    return (currentSettings && currentSettings.custom_themes) || [];
}

// Tells the other windows (verifier) to re-read the appearance settings.
function broadcastAppearance() {
    try { window.__TAURI__.event.emit('appearance-changed', {}); } catch(e) {}
}

function buildThemeOptions() {
    var sel = document.getElementById('ap-theme');
    sel.innerHTML = '';
    [['default', 'Follow system'], ['light', 'Light'], ['dark', 'Dark']].forEach(function(o) {
        var opt = document.createElement('option');
        opt.value = o[0]; opt.textContent = o[1];
        sel.appendChild(opt);
    });
    var list = customThemes();
    if (list.length) {
        var group = document.createElement('optgroup');
        group.label = 'Custom';
        list.forEach(function(t) {
            var opt = document.createElement('option');
            opt.value = 'custom:' + t.name; opt.textContent = t.name;
            group.appendChild(opt);
        });
        sel.appendChild(group);
    }
}

function syncPickers() {
    var c = apPreview || BartlebyAppearance.currentColors();
    AP_COLORS.forEach(function(k) { document.getElementById('ap-' + k).value = c[k]; });
}

function setPreviewState(dirty) {
    document.getElementById('ap-reset').classList.toggle('hidden', !dirty);
    document.getElementById('ap-dirty').classList.toggle('hidden', !dirty);
}

function refreshAppearanceTab() {
    if (!currentSettings) return;
    document.getElementById('ap-skin').value = currentSettings.skin;
    document.getElementById('ap-scale').value = String(Number(currentSettings.ui_scale) || 1);
    if (!document.getElementById('ap-scale').value) document.getElementById('ap-scale').value = '1';
    buildThemeOptions();
    var sel = document.getElementById('ap-theme');
    sel.value = currentSettings.theme || 'default';
    if (sel.value !== (currentSettings.theme || 'default')) sel.value = 'default'; // deleted custom theme
    document.getElementById('ap-delete').classList.toggle('hidden', sel.value.indexOf('custom:') !== 0);
    syncPickers();
    setPreviewState(apPreview !== null);
}

// Re-applies the saved appearance, then re-applies any unsaved colour preview.
async function reapplyAppearance() {
    await BartlebyAppearance.apply(currentSettings);
    if (apPreview) BartlebyAppearance.applyColors(apPreview);
    refreshAppearanceTab();
}

// After a theme choice: the unsaved colour preview is dropped.
async function showChosenAppearance() {
    apPreview = null;
    await reapplyAppearance();
}

document.getElementById('ap-skin').addEventListener('change', async function(e) {
    currentSettings.skin = e.target.value;
    await reapplyAppearance();   // keeps an unsaved colour preview
});

document.getElementById('ap-scale').addEventListener('change', async function(e) {
    currentSettings.ui_scale = Number(e.target.value) || 1;
    await reapplyAppearance();
});

document.getElementById('ap-theme').addEventListener('change', function(e) {
    currentSettings.theme = e.target.value;
    showChosenAppearance();            // picking a theme discards the unsaved preview
});

AP_COLORS.forEach(function(key) {
    document.getElementById('ap-' + key).addEventListener('input', function() {
        apPreview = {};
        AP_COLORS.forEach(function(k) { apPreview[k] = document.getElementById('ap-' + k).value; });
        BartlebyAppearance.applyColors(apPreview);
        setPreviewState(true);
    });
});

document.getElementById('ap-reset').addEventListener('click', function() {
    apPreview = null;
    reapplyAppearance();
});

document.getElementById('ap-delete').addEventListener('click', async function() {
    var theme = currentSettings.theme || '';
    if (theme.indexOf('custom:') !== 0) return;
    var name = theme.slice(7);
    var ok = await confirmDialog('Delete theme', 'Delete the colour theme "' + name + '"?', 'Delete', 'Cancel', true);
    if (!ok) return;
    currentSettings.custom_themes = customThemes().filter(function(t) { return t.name !== name; });
    currentSettings.theme = 'default';
    showChosenAppearance();
});

function showNameRow(show) {
    document.getElementById('ap-name-row').classList.toggle('hidden', !show);
    if (show) {
        var input = document.getElementById('ap-name');
        var theme = currentSettings.theme || '';
        input.value = theme.indexOf('custom:') === 0 ? theme.slice(7) : '';
        input.focus();
        input.select();
    }
}

document.getElementById('ap-save-as').addEventListener('click', function() { showNameRow(true); });
document.getElementById('ap-name-cancel').addEventListener('click', function() { showNameRow(false); });
document.getElementById('ap-name').addEventListener('keydown', function(e) {
    if (e.key === 'Enter')  document.getElementById('ap-name-ok').click();
    if (e.key === 'Escape') { e.stopPropagation(); showNameRow(false); }
});

document.getElementById('ap-name-ok').addEventListener('click', async function() {
    var name = document.getElementById('ap-name').value.trim();
    if (!name) { document.getElementById('ap-name').focus(); return; }
    var list = customThemes().slice();
    var existing = list.filter(function(t) { return t.name === name; })[0];
    if (existing) {
        var ok = await confirmDialog('Replace theme', 'A theme named "' + name + '" already exists. Replace it?', 'Replace', 'Cancel', false);
        if (!ok) return;
    }
    var c = apPreview || BartlebyAppearance.currentColors();
    var entry = { name: name, bg: c.bg, fg: c.fg, text: c.text, accent: c.accent };
    if (existing) list[list.indexOf(existing)] = entry; else list.push(entry);
    currentSettings.custom_themes = list;
    currentSettings.theme = 'custom:' + name;
    showNameRow(false);
    showChosenAppearance();
});

// Main window title bar: drag region, window buttons, rounded frame.
// Closing goes through window.close() → Rust CloseRequested → the
// "app-close-requested" guard below, which warns if a copy is running.
BartlebyAppearance.initChrome({
    titlebar:   document.getElementById('titlebar'),
    titleAfter: document.getElementById('project-btn'),
    title:      'Bartleby'
});

// ── Settings modal ────────────────────────────────────────────────────────────

// Nothing is applied before Save, whatever the tab, and the window closes only
// with Save or Cancel: a click beside it does nothing.
var settingsBefore = null;   // content of every tab when the settings were opened

function readAppearance() {
    return JSON.parse(JSON.stringify({
        skin: currentSettings.skin, theme: currentSettings.theme, custom_themes: customThemes(),
        ui_scale: Number(currentSettings.ui_scale) || 1,
    }));
}

function readSettingsTabs() {
    return { report: readReportFields(), structure: readStructureFields(), appearance: readAppearance(),
             updates: document.getElementById('chk-updates').checked, email: readEmailFields() };
}

function settingsDirty() {
    return !settingsOverlay.classList.contains('hidden') && settingsBefore !== null
        && (apPreview !== null
            || JSON.stringify(readSettingsTabs()) !== JSON.stringify(settingsBefore));
}

// Hamburger → open settings.
menuBtn.addEventListener('click', function() {
    if (!currentSettings || !settingsOverlay.classList.contains('hidden')) return;
    populateReportFields(); populateStructureFields(); refreshAppearanceTab(); populateEmailFields();
    document.getElementById('chk-updates').checked = currentSettings.check_updates !== false;
    document.getElementById('update-check-status').textContent = '';
    reportHistory.reset(); structureHistory.reset();
    settingsBefore = readSettingsTabs();
    settingsOverlay.classList.remove('hidden');
});

function closeSettings() {
    showNameRow(false);
    settingsOverlay.classList.add('hidden');
    settingsBefore = null;
}

document.getElementById('settings-cancel').addEventListener('click', function() {
    if (settingsBefore) {
        var changed = apPreview !== null
            || JSON.stringify(readAppearance()) !== JSON.stringify(settingsBefore.appearance);
        Object.assign(currentSettings, settingsBefore.appearance);
        apPreview = null;
        if (changed) reapplyAppearance();
    }
    closeSettings();
});

document.getElementById('settings-save').addEventListener('click', async function() {
    if (!currentSettings) { closeSettings(); return; }
    // Colours picked but not saved as a theme have nowhere to go: ask.
    if (apPreview) {
        var choice = await showChoice('Unsaved colours',
            'The colours you picked are not saved as a theme.', [
                { label: 'Back',             value: 'back' },
                { label: 'Discard colours',  value: 'discard' },
                { label: 'Save as a theme…', value: 'name', kind: 'suggested' },
            ]);
        if (choice === 'name') {
            document.querySelector('.settings-tab-btn[data-tab="appearance"]').click();
            showNameRow(true);
        }
        if (choice !== 'discard') return;
        apPreview = null;
        await reapplyAppearance();
    }
    Object.assign(currentSettings, readReportFields());
    currentSettings.folder_var_date_format =
        document.getElementById('s-date-format').value.trim() || '%Y-%m-%d';
    currentSettings.folder_shoot_day  = document.getElementById('s-shoot-day').value.trim();
    currentSettings.folder_variables  = collectFolderVars();
    currentSettings.folder_presets    = collectStructPresets();
    currentSettings.check_updates     = document.getElementById('chk-updates').checked;
    await saveEmailFields();
    closeSettings();
    refreshPreviewSoon();
    await persistSettings();
    broadcastAppearance();
    refreshProjectState(); // the shooting day may have changed
});

// Tab switching.
document.querySelectorAll('.settings-tab-btn').forEach(function(btn) {
    btn.addEventListener('click', function() {
        document.querySelectorAll('.settings-tab-btn').forEach(function(b) { b.classList.remove('active'); });
        btn.classList.add('active');
        document.querySelectorAll('.settings-panel').forEach(function(p) { p.classList.add('hidden'); });
        document.getElementById('stab-' + btn.dataset.tab).classList.remove('hidden');
    });
});

// "Active columns" help button: explains how metadata is read and what may be
// missing. Shown on hover, pinned open on click; closed by any click outside it
// (which also covers closing the settings or switching tab) or by Escape.
// The popover is position:fixed and placed here, because the tab card scrolls
// and would clip an absolutely positioned bubble.
(function() {
    var btn = document.getElementById('cols-help-btn');
    var pop = document.getElementById('cols-help-popover');
    if (!btn || !pop) return;
    var pinned = false;

    // Never covers the button (a covered button fires mouseleave at once and
    // the popover would flicker): opens below if it fits, else above if it
    // fits, else on the roomier side with a reduced height (it scrolls).
    function place() {
        var margin = 16, gap = 6;
        var r = btn.getBoundingClientRect();
        pop.style.maxHeight = '';                 // measure at CSS max height
        var w = pop.offsetWidth;
        var h = pop.offsetHeight;
        var below = window.innerHeight - r.bottom - gap - margin;
        var above = r.top - gap - margin;
        var top;
        if (h <= below)      { top = r.bottom + gap; }
        else if (h <= above) { top = r.top - gap - h; }
        else if (below >= above) {
            pop.style.maxHeight = below + 'px';
            top = r.bottom + gap;
        } else {
            pop.style.maxHeight = above + 'px';
            top = r.top - gap - pop.offsetHeight;
        }
        var left = Math.max(margin, Math.min(r.right - w, window.innerWidth - w - margin));
        pop.style.left = left + 'px';
        pop.style.top  = top + 'px';
    }
    function show() {
        pop.classList.remove('hidden');
        place();
    }
    function hide() {
        pinned = false;
        pop.classList.add('hidden');
        btn.setAttribute('aria-expanded', 'false');
    }

    btn.addEventListener('mouseenter', show);
    btn.addEventListener('focus', show);
    btn.addEventListener('mouseleave', function() { if (!pinned) pop.classList.add('hidden'); });
    btn.addEventListener('blur', function() { if (!pinned) pop.classList.add('hidden'); });
    btn.addEventListener('click', function(e) {
        e.stopPropagation();
        pinned = !pinned;
        btn.setAttribute('aria-expanded', pinned ? 'true' : 'false');
        if (pinned) show(); else hide();
    });
    // Capture phase: runs before any other click handler (backdrop, close
    // buttons, tabs), so the popover never outlives the settings panel.
    document.addEventListener('click', function(e) {
        if (pop.classList.contains('hidden')) return;
        if (pop.contains(e.target) || btn.contains(e.target)) return;
        hide();
    }, true);
    document.addEventListener('keydown', function(e) {
        if (e.key === 'Escape' && !pop.classList.contains('hidden')) { e.stopPropagation(); hide(); }
    }, true);
    window.addEventListener('resize', function() { if (!pop.classList.contains('hidden')) place(); });
    var card = btn.closest('.tab-scroll-card');
    if (card) card.addEventListener('scroll', function() { if (!pop.classList.contains('hidden')) place(); });
})();

// ── Report columns ────────────────────────────────────────────────────────────
// Same columns, groups and order as report_columns.rs. The keys are fields of
// the Rust Settings struct, where they hold the defaults; a job with its own
// set keeps it in card.dataset.columns (JSON {key: bool}).
var REPORT_COLUMNS = [
    { title: 'File', cols: [
        ['col_name', 'Name'], ['col_type', 'Type'], ['col_size', 'Size'],
        ['col_duration', 'Duration'], ['col_md5', 'Checksum'],
    ] },
    { title: 'Picture', cols: [
        ['col_resolution', 'Resolution'], ['col_codec', 'Codec'], ['col_bit_depth', 'Bit Depth'],
        ['col_chroma', 'Chroma'], ['col_color_space', 'Gamut'], ['col_transfer', 'Gamma / Log'],
        ['col_camera', 'Camera'], ['col_iso', 'ISO'], ['col_white_balance', 'White Balance'],
    ] },
    { title: 'Sound', cols: [
        ['col_audio_codec', 'Codec'], ['col_audio_bit_depth', 'Bit Depth'],
        ['col_sample_rate', 'Sample Rate'], ['col_audio_channels', 'Channels'],
    ] },
];

// Fills `container` with the column toggles, one switch per group on top.
function buildColumnToggles(container) {
    REPORT_COLUMNS.forEach(function(group) {
        var box  = document.createElement('div');
        box.className = 'col-group';
        var head = document.createElement('div');
        head.className = 'col-group-head';
        head.appendChild(document.createTextNode(group.title));
        var all = makeJobToggle('col-group-all', 'All', false);
        all.title = 'Show or hide the whole group';
        head.appendChild(all);
        box.appendChild(head);

        var grid = document.createElement('div');
        grid.className = 'col-grid';
        group.cols.forEach(function(c) {
            var lbl = makeJobToggle('col-chk', c[1], false);
            lbl.querySelector('input').dataset.col = c[0];
            grid.appendChild(lbl);
        });
        box.appendChild(grid);
        container.appendChild(box);

        all.querySelector('input').addEventListener('change', function() {
            var on = this.checked;
            grid.querySelectorAll('[data-col]').forEach(function(cb) { cb.checked = on; });
        });
        grid.addEventListener('change', function() { syncColumnGroups(container); });
    });
}

// The group switch is on when every column of the group is.
function syncColumnGroups(container) {
    container.querySelectorAll('.col-group').forEach(function(box) {
        box.querySelector('.col-group-all').checked =
            Array.from(box.querySelectorAll('[data-col]')).every(function(cb) { return cb.checked; });
    });
}

function setColumnToggles(container, columns) {
    container.querySelectorAll('[data-col]').forEach(function(cb) {
        cb.checked = !!columns[cb.dataset.col];
    });
    syncColumnGroups(container);
}

function readColumnToggles(container) {
    var columns = {};
    container.querySelectorAll('[data-col]').forEach(function(cb) {
        columns[cb.dataset.col] = cb.checked;
    });
    return columns;
}

function defaultColumns() {
    var columns = {};
    REPORT_COLUMNS.forEach(function(group) {
        group.cols.forEach(function(c) { columns[c[0]] = !!(currentSettings && currentSettings[c[0]]); });
    });
    return columns;
}

// The job's own columns, or null when it follows the defaults.
function jobColumns(card) {
    try { return JSON.parse(card.dataset.columns || 'null'); } catch(e) { return null; }
}

buildColumnToggles(document.getElementById('s-columns'));
buildColumnToggles(document.getElementById('rset-columns'));

// Report tweaks tab — populate fields from currentSettings.
function populateReportFields() { showReportFields(currentSettings); }

function showReportFields(f) {
    document.getElementById('s-company').value = f.company       || '';
    document.getElementById('s-contact').value = f.contact_name  || '';
    document.getElementById('s-email').value   = f.email         || '';
    document.getElementById('s-phone').value   = f.phone         || '';
    document.getElementById('s-project').value = f.project_title || '';
    var logoEl = document.getElementById('s-logo');
    if (logoEl) logoEl.value = f.logo_path || '';
    var a1 = document.getElementById('s-accent1');
    if (a1) a1.value = f.accent_color_1 || '#1F9EDE';
    setRadio('report-layout', f.report_layout === 'portrait' ? 'portrait' : 'landscape');
    document.getElementById('report-dark').checked = f.report_theme === 'dark';
    drawReportMocks();
    setColumnToggles(document.getElementById('s-columns'), f);
    var chkOpenEl = document.getElementById('chk-open');
    if (chkOpenEl) chkOpenEl.checked = f.open_dest || false;
}

// Content of the Report tweaks tab: fields of the Rust Settings struct.
function readReportFields() {
    return Object.assign({
        project_title:  document.getElementById('s-project').value,
        company:        document.getElementById('s-company').value,
        contact_name:   document.getElementById('s-contact').value,
        email:          document.getElementById('s-email').value,
        phone:          document.getElementById('s-phone').value,
        logo_path:      document.getElementById('s-logo').value,
        accent_color_1: document.getElementById('s-accent1').value.toUpperCase(),
        report_layout:  getRadio('report-layout') || 'landscape',
        report_theme:   document.getElementById('report-dark').checked ? 'dark' : 'light',
        open_dest:      document.getElementById('chk-open').checked,
    }, readColumnToggles(document.getElementById('s-columns')));
}

function reportFieldsChanged(e) { drawReportMocks(); reportHistory.record(typingKey(e)); }

function setRadio(name, value) {
    document.querySelectorAll('input[name="' + name + '"]').forEach(function(r) {
        r.checked = r.value === value;
    });
}
function getRadio(name) {
    var r = document.querySelector('input[name="' + name + '"]:checked');
    return r ? r.value : '';
}

// Miniature report pages of the two layouts, drawn with the light / dark
// switch and the accent colour selected now.
function drawReportMocks() {
    var dark = document.getElementById('report-dark').checked;
    var theme = dark ? 'dark' : 'light';
    var accentEl = document.getElementById('s-accent1');
    var accent = accentEl ? accentEl.value : '#1F9EDE';
    document.querySelectorAll('.look-thumb').forEach(function(el) {
        el.innerHTML = reportMockHtml(el.dataset.value, theme, accent);
    });
    // (Not :has(input:checked): older WebKitGTK builds lack it.)
    document.querySelectorAll('.look-choice').forEach(function(c) {
        c.classList.toggle('checked', c.querySelector('input').checked);
    });
    document.querySelectorAll('.look-theme-name').forEach(function(n) {
        n.classList.toggle('on', n.dataset.theme === theme);
    });
}

function reportMockHtml(layout, theme, accent) {
    var h = '<span class="mock-page mock-' + layout + ' mock-' + theme + '">';
    h += '<span class="mock-title"></span><span class="mock-sub"></span>';
    h += '<span class="mock-band" style="background:' + accent + '"></span>';
    for (var r = 0; r < 4; r++) {
        h += '<span class="mock-row' + (r % 2 ? '' : ' alt') + '"><span class="mock-thumb"></span>';
        if (layout === 'portrait') {
            for (var c = 0; c < 3; c++) {
                h += '<span class="mock-cell">';
                for (var k = 0; k < (c === 1 ? 4 : 3); k++) h += '<span class="mock-line"></span>';
                h += '</span>';
            }
        } else {
            for (var v = 0; v < 9; v++) h += '<span class="mock-val"></span>';
        }
        h += '</span>';
    }
    return h + '</span>';
}

// A click on "Light" or "Dark" next to the switch selects that theme.
document.querySelectorAll('.look-theme-name').forEach(function(n) {
    n.addEventListener('click', function() {
        var box = document.getElementById('report-dark');
        var dark = n.dataset.theme === 'dark';
        if (box.checked === dark) return;
        box.checked = dark;
        box.dispatchEvent(new Event('change', { bubbles: true }));
    });
});
document.getElementById('stab-report').addEventListener('input',  reportFieldsChanged);
document.getElementById('stab-report').addEventListener('change', reportFieldsChanged);

// ── Undo / redo (Report tweaks and Variables tabs) ────────────────────────────
// One history per tab, started when the settings open. A step is a snapshot
// of the whole tab. Consecutive edits of one text field are a single step, until
// the typing pauses for a second.
var HISTORY_MAX   = 200;
var TYPING_PAUSE  = 1000;   // ms

// snapshot() returns the tab's content, restore(content) shows it.
function makeHistory(snapshot, restore) {
    var undo = [], redo = [];
    var last = null;                    // JSON of the content shown
    var lastKey = null, lastTime = 0;   // field being typed in

    function go(from, to) {
        if (!from.length) return;
        to.push(last);
        last = from.pop();
        lastKey = null;
        restore(JSON.parse(last));
    }
    return {
        // Call after any change. `key` identifies the text field being typed in
        // (null for other changes). Returns false when nothing changed.
        record: function(key) {
            var now  = Date.now();
            var snap = JSON.stringify(snapshot());
            if (snap === last) return false;
            var sameTyping = key && key === lastKey && now - lastTime < TYPING_PAUSE;
            if (!sameTyping && last !== null) {
                undo.push(last);
                if (undo.length > HISTORY_MAX) undo.shift();
            }
            redo = [];
            last = snap; lastKey = key || null; lastTime = now;
            return true;
        },
        // The content shown now is the starting point.
        reset: function() {
            undo = []; redo = [];
            last = JSON.stringify(snapshot());
            lastKey = null;
        },
        undo:    function() { go(undo, redo); },
        redo:    function() { go(redo, undo); },
    };
}

// The text or colour input an event comes from, null for any other control.
function typingKey(e) {
    var el = e && e.target;
    return el && el.tagName === 'INPUT' && el.type !== 'checkbox' && el.type !== 'radio' ? el : null;
}

var reportHistory    = makeHistory(readReportFields,    showReportFields);
var structureHistory = makeHistory(readStructureFields, showStructureFields);

// Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y (Cmd on macOS) on the visible tab. It replaces
// the text field's own undo, which knows nothing of removed rows or switches.
document.addEventListener('keydown', function(e) {
    if (!(e.ctrlKey || e.metaKey) || e.altKey) return;
    if (settingsOverlay.classList.contains('hidden')) return;
    var key = e.key.toLowerCase();
    var isUndo = key === 'z' && !e.shiftKey;
    var isRedo = (key === 'z' && e.shiftKey) || key === 'y';
    if (!isUndo && !isRedo) return;
    var history = !document.getElementById('stab-report').classList.contains('hidden')    ? reportHistory
                : !document.getElementById('stab-structure').classList.contains('hidden') ? structureHistory
                : null;
    if (!history || !currentSettings) return;
    e.preventDefault();
    if (isUndo) history.undo(); else history.redo();
});

// Logo picker — Browse.
document.getElementById('s-logo-btn').addEventListener('click', async function() {
    try {
        var path = await window.__TAURI__.dialog.open({
            filters: [{ name: 'Image', extensions: ['png', 'jpg', 'jpeg'] }],
            multiple:  false,
            directory: false,
        });
        if (path) {
            document.getElementById('s-logo').value = path;
            reportFieldsChanged();
        }
    } catch(e) {
        console.warn('Logo picker failed:', e);
    }
});

// Logo picker — Clear.
document.getElementById('s-logo-clear').addEventListener('click', function() {
    document.getElementById('s-logo').value = '';
    reportFieldsChanged();
});

// ── Job queue management ──────────────────────────────────────────────────────
var currentJobPrefix = '';

function addDestRowToJob(destListEl, initialValue) {
    var item = document.createElement('div');
    item.className = 'dest-item';

    var row = document.createElement('div');
    row.className = 'dest-row';

    var input = document.createElement('input');
    input.type = 'text';
    input.placeholder = 'Destination… (or drag & drop)';

    var browseBtn = document.createElement('button');
    browseBtn.className = 'icon-btn';
    browseBtn.title = 'Browse…';
    browseBtn.innerHTML = '<svg width="18" height="18"><use href="#ico-folder"/></svg>';

    var removeBtn = document.createElement('button');
    removeBtn.className = 'icon-btn icon-btn-danger';
    removeBtn.title = 'Remove';
    removeBtn.innerHTML = '<svg width="16" height="16"><use href="#ico-close"/></svg>';

    var volInfoEl = createVolInfoEl();

    browseBtn.addEventListener('click', async function() {
        var p = await pickFolder();
        if (p) { input.value = shortenPath(p); updateVolInfo(volInfoEl, input.value); }
    });
    removeBtn.addEventListener('click', function() { item.remove(); });
    makeVolInfoWatcher(input, volInfoEl);

    row.appendChild(input);
    row.appendChild(browseBtn);
    row.appendChild(removeBtn);
    item.appendChild(row);
    item.appendChild(volInfoEl);
    destListEl.appendChild(item);

    if (initialValue) { input.value = initialValue; updateVolInfo(volInfoEl, input.value); }
}

// Helper: create a toggle switch element for the per-job options row.
function makeJobToggle(cls, labelText, checked) {
    var lbl = document.createElement('label');
    lbl.className = 'toggle-label';
    var chk = document.createElement('input');
    chk.type = 'checkbox';
    chk.className = cls;
    chk.checked = !!checked;
    var track = document.createElement('span');
    track.className = 'toggle-track';
    var thumb = document.createElement('span');
    thumb.className = 'toggle-thumb';
    track.appendChild(thumb);
    lbl.appendChild(chk);
    lbl.appendChild(track);
    lbl.appendChild(document.createTextNode(labelText));
    return lbl;
}

// ── Job status (DaVinci-style queue state) ─────────────────────────────────────
// Persisted on the card via dataset.status ∈ {idle, running, done, failed}.
// Survives across copy launches because the cards themselves persist in the DOM.
function setJobStatus(card, status) {
    if (!card) return;
    card.dataset.status = status;
    // Tint the job title green/red once the job finishes.
    var nameInput = card.querySelector('.job-name-input');
    if (nameInput) {
        nameInput.classList.toggle('job-done',   status === 'done');
        nameInput.classList.toggle('job-failed', status === 'failed');
    }
    var badge = card.querySelector('.job-status-badge');
    if (!badge) return;
    badge.dataset.status = status;
    // Idle/"to do": show nothing — keeps the header clean until the job runs.
    if (status === 'idle') {
        badge.style.display = 'none';
        badge.innerHTML = '';
        return;
    }
    badge.style.display = '';
    var map = {
        running: { icon: '',           text: 'Running' },
        done:    { icon: '#ico-check', text: 'Done'    },
        failed:  { icon: '#ico-close', text: 'Failed'  },
    };
    var m = map[status] || map.running;
    badge.innerHTML = (m.icon ? '<svg><use href="' + m.icon + '"/></svg>' : '') + m.text;
}

function addJob() {
    var jobCard = document.createElement('section');
    jobCard.className = 'group job-group';

    // ── Job header ────────────────────────────────────────────────────────────
    var headerRow = document.createElement('div');
    headerRow.className = 'job-header-row';

    var label = document.createElement('input');
    label.type = 'text';
    label.className = 'job-label job-name-input';
    label.placeholder = 'Job';
    label.title = 'Job name (optional)';
    label.spellcheck = false;

    var removeJobBtn = document.createElement('button');
    removeJobBtn.className = 'icon-btn icon-btn-danger job-remove-btn';
    removeJobBtn.title = 'Remove this job';
    removeJobBtn.innerHTML = '<svg width="14" height="14"><use href="#ico-close"/></svg>';
    removeJobBtn.addEventListener('click', async function(e) {
        e.stopPropagation();
        if (copyInProgress) return;
        // Ask before discarding a job that has been set up (source or a
        // destination filled in); an empty job goes without a question.
        var srcEl = jobCard.querySelector('.job-src-input');
        var configured = (srcEl && srcEl.value.trim() !== '') ||
            Array.prototype.some.call(jobCard.querySelectorAll('.job-dest-list input[type="text"]'),
                function(i) { return i.value.trim() !== ''; });
        if (configured) {
            var only = jobsContainer.querySelectorAll('.job-group').length <= 1;
            var name = (jobCard.querySelector('.job-label') || {}).value || '';
            var ok = await confirmDialog(
                only ? 'Clear this job?' : 'Remove this job?',
                (name ? '"' + name + '"\n\n' : '') +
                (only ? 'Its source, destinations and options will be cleared.'
                      : 'It will be removed from the list with its source, destinations and options.'),
                only ? 'Clear' : 'Remove', 'Cancel', true);
            if (!ok || copyInProgress) return;
        }
        var wasSelected = jobCard.classList.contains('job-selected');
        var wasLast = jobsContainer.querySelectorAll('.job-group').length <= 1;
        jobCard.remove();
        // The list never stays empty: removing the only job (badly set up,
        // or already done) leaves a fresh empty one in its place.
        if (wasLast) { addJob(); return; }
        renumberJobs();
        if (wasSelected) {
            setSelectedJob(jobsContainer.querySelector('.job-group') || null);
        }
        refreshPreviewSoon();
    });

    var statusBadge = document.createElement('span');
    statusBadge.className = 'job-status-badge';
    statusBadge.title = 'Job status — right-click the job to reset it';

    var emailBtn = document.createElement('button');
    emailBtn.className = 'job-structure-btn job-email-btn email-plane';
    emailBtn.innerHTML = '<svg><use href="#ico-plane"/></svg>';
    emailBtn.addEventListener('click', async function(e) {
        e.stopPropagation();
        if (copyInProgress || queueEmail) return;
        var on = jobCard.dataset.email !== '1';
        if (on && !(await emailToggleAllowed())) return;
        if (on) jobCard.dataset.email = '1'; else delete jobCard.dataset.email;
        refreshEmailButtons();
    });

    headerRow.appendChild(label);
    headerRow.appendChild(statusBadge);
    headerRow.appendChild(removeJobBtn);
    jobCard.appendChild(headerRow);

    setJobStatus(jobCard, 'idle');

    // Right-click anywhere on the card (except text fields) → status menu.
    jobCard.addEventListener('contextmenu', function(e) {
        if (e.target.closest('input, textarea, select')) return;
        e.preventDefault();
        showJobCtxMenu(e.clientX, e.clientY, jobCard);
    });

    // ── Card body ─────────────────────────────────────────────────────────────
    var card = document.createElement('div');
    card.className = 'card';

    var jobBody = document.createElement('div');
    jobBody.className = 'job-body';

    // ── Source section ────────────────────────────────────────────────────────
    var srcSection = document.createElement('div');
    srcSection.className = 'job-src-section';

    var srcLabel = document.createElement('div');
    srcLabel.className = 'job-subsection-label';
    srcLabel.textContent = 'Source';
    srcSection.appendChild(srcLabel);

    var srcRow = document.createElement('div');
    srcRow.className = 'row';

    var srcInputEl = document.createElement('input');
    srcInputEl.type = 'text';
    srcInputEl.className = 'job-src-input';
    srcInputEl.placeholder = 'Source… (or drag & drop)';

    var srcBrowseBtn = document.createElement('button');
    srcBrowseBtn.className = 'icon-btn';
    srcBrowseBtn.title = 'Browse…';
    srcBrowseBtn.innerHTML = '<svg width="18" height="18"><use href="#ico-folder"/></svg>';
    var srcVolInfo = createVolInfoEl();
    makeSrcInfoWatcher(srcInputEl, srcVolInfo);

    srcBrowseBtn.addEventListener('click', async function() {
        var p = await pickFolder();
        if (p) { srcInputEl.value = shortenPath(p); updateSrcInfo(srcVolInfo, srcInputEl.value); }
    });

    srcRow.appendChild(srcInputEl);
    srcRow.appendChild(srcBrowseBtn);
    srcSection.appendChild(srcRow);
    srcSection.appendChild(srcVolInfo);

    // Copy-as-subfolder toggle
    var subfolderRow = document.createElement('div');
    subfolderRow.className = 'row subfolder-row';
    var subfolderLbl = document.createElement('label');
    subfolderLbl.className = 'toggle-label subfolder-label';
    var subfolderChk = document.createElement('input');
    subfolderChk.type = 'checkbox';
    subfolderChk.className = 'job-subfolder-chk';
    var toggleTrack = document.createElement('span');
    toggleTrack.className = 'toggle-track';
    var toggleThumb = document.createElement('span');
    toggleThumb.className = 'toggle-thumb';
    toggleTrack.appendChild(toggleThumb);
    var subfolderTxt = document.createTextNode('Copy folder itself into destination');
    subfolderLbl.appendChild(subfolderChk);
    subfolderLbl.appendChild(toggleTrack);
    subfolderLbl.appendChild(subfolderTxt);
    subfolderRow.appendChild(subfolderLbl);
    srcSection.appendChild(subfolderRow);

    jobBody.appendChild(srcSection);

    // ── Vertical separator ────────────────────────────────────────────────────
    var vsep = document.createElement('div');
    vsep.className = 'job-vsep';
    vsep.innerHTML = '<div class="job-vsep-line"></div>';
    jobBody.appendChild(vsep);

    // ── Destinations section ──────────────────────────────────────────────────
    var destSection = document.createElement('div');
    destSection.className = 'job-dest-section';

    var destSectionLabel = document.createElement('div');
    destSectionLabel.className = 'job-subsection-label';
    destSectionLabel.textContent = 'Destinations';
    destSection.appendChild(destSectionLabel);

    var destListEl = document.createElement('div');
    destListEl.className = 'job-dest-list';
    destSection.appendChild(destListEl);

    var addDestBtn = document.createElement('button');
    addDestBtn.className = 'flat-btn';
    addDestBtn.textContent = '+ Add a destination';
    addDestBtn.addEventListener('click', function() { addDestRowToJob(destListEl); });
    destSection.appendChild(addDestBtn);

    jobBody.appendChild(destSection);
    card.appendChild(jobBody);

    // ── Per-job options row: hash + CSV + PDF + HTML ──────────────────────────
    var jobOptsRow = document.createElement('div');
    jobOptsRow.className = 'job-options-row';

    var hashSel = document.createElement('select');
    hashSel.className = 'job-hash-select';
    hashSel.title = 'Hash algorithm — controls verification and checksum file output';
    [
        ['none',   'No hash'],
        ['size',   'Size only'],
        ['md5',    '.MD5'],
        ['sha1',   '.SHA1'],
        ['xxh64',  '.XXH64'],
        ['xxh3',   '.XXH3-64'],
        ['xxh128', '.XXH128'],
        ['c4',     'C4 ID'],
    ].forEach(function(pair) {
        var opt = document.createElement('option');
        opt.value       = pair[0];
        opt.textContent = pair[1];
        hashSel.appendChild(opt);
    });
    hashSel.value = defaultHashAlgo;
    jobOptsRow.appendChild(hashSel);

    var csvLbl  = makeJobToggle('job-chk-csv',  '.CSV',  defaultGenCsv);
    var pdfLbl  = makeJobToggle('job-chk-pdf',  '.PDF',  defaultGenPdf);
    var htmlLbl = makeJobToggle('job-chk-html', '.HTML', defaultGenHtml);
    jobOptsRow.appendChild(csvLbl);
    jobOptsRow.appendChild(pdfLbl);
    jobOptsRow.appendChild(htmlLbl);

    csvLbl.querySelector('.job-chk-csv').addEventListener('change', function() {
        defaultGenCsv = this.checked;
        currentSettings.gen_csv = this.checked;
        invoke('save_settings', { newSettings: currentSettings }).catch(function(){});
    });
    pdfLbl.querySelector('.job-chk-pdf').addEventListener('change', function() {
        defaultGenPdf = this.checked;
        currentSettings.gen_pdf = this.checked;
        invoke('save_settings', { newSettings: currentSettings }).catch(function(){});
    });
    htmlLbl.querySelector('.job-chk-html').addEventListener('change', function() {
        defaultGenHtml = this.checked;
        currentSettings.gen_html = this.checked;
        invoke('save_settings', { newSettings: currentSettings }).catch(function(){});
    });

    var mhlLbl = makeJobToggle('job-chk-mhl', '.MHL', defaultGenMhl);
    var mhlChkInit = mhlLbl.querySelector('.job-chk-mhl');
    if (hashSel.value === 'none' || hashSel.value === 'size') {
        mhlChkInit.disabled = true;
        mhlLbl.classList.add('toggle-disabled');
    }
    jobOptsRow.appendChild(mhlLbl);

    mhlChkInit.addEventListener('change', function() {
        defaultGenMhl = this.checked;
        currentSettings.gen_mhl = this.checked;
        invoke('save_settings', { newSettings: currentSettings }).catch(function(){});
    });

    hashSel.addEventListener('change', function() {
        var mhlChkEl = jobOptsRow.querySelector('.job-chk-mhl');
        var mhlLblEl = mhlChkEl ? mhlChkEl.closest('.toggle-label') : null;
        var disable  = hashSel.value === 'none' || hashSel.value === 'size';
        if (mhlChkEl) mhlChkEl.disabled = disable;
        if (mhlLblEl) mhlLblEl.classList.toggle('toggle-disabled', disable);
        // Remember the choice for new jobs and the next launch, like the
        // report toggles.
        defaultHashAlgo = hashSel.value;
        currentSettings.hash_algo = hashSel.value;
        invoke('save_settings', { newSettings: currentSettings }).catch(function(){});
    });

    var commentBtn = document.createElement('button');
    commentBtn.className = 'job-comment-btn';
    commentBtn.title = 'Add a note (shown in reports)';
    commentBtn.textContent = 'T';
    commentBtn.addEventListener('click', function() { openCommentModal(jobCard); });

    var templateInput = document.createElement('input');
    templateInput.type = 'text';
    templateInput.className = 'job-template-input';
    templateInput.placeholder = '#preset or %var';
    templateInput.title = 'Folder structure: type # for presets, % for variables';
    templateInput.spellcheck = false;
    attachTemplateAutocomplete(templateInput, jobCard);

    var structureBtn = document.createElement('button');
    structureBtn.className = 'job-structure-btn';
    structureBtn.title = 'Folder structure for this job';
    structureBtn.innerHTML = '<svg><use href="#ico-folder-tree"/></svg>';
    structureBtn.addEventListener('click', function() { openStructurePopup(jobCard); });

    var reportSettingsBtn = document.createElement('button');
    reportSettingsBtn.className = 'job-structure-btn job-report-settings-btn';
    reportSettingsBtn.title = 'Report settings for this job';
    reportSettingsBtn.innerHTML = '<svg><use href="#ico-report-settings"/></svg>';
    reportSettingsBtn.addEventListener('click', function(e) {
        e.stopPropagation();
        openReportSettingsPopup(jobCard);
    });

    // Trailing group after the MHL toggle: template / structure / note / report-settings / email.
    jobOptsRow.appendChild(templateInput);
    jobOptsRow.appendChild(structureBtn);
    jobOptsRow.appendChild(commentBtn);
    jobOptsRow.appendChild(reportSettingsBtn);
    jobOptsRow.appendChild(emailBtn);
    var resolveBtn = document.createElement('button');
    resolveBtn.className = 'job-structure-btn job-resolve-btn';
    resolveBtn.title = 'Send to DaVinci Resolve: bin, timeline, proxies';
    resolveBtn.innerHTML = '<svg><use href="#ico-resolve"/></svg>';
    resolveBtn.addEventListener('click', function(e) {
        e.stopPropagation();
        openSendWindow(jobCard);
    });
    jobOptsRow.appendChild(resolveBtn);

    card.appendChild(jobOptsRow);

    jobCard.appendChild(card);

    // ── Per-job progress bar ──────────────────────────────────────────────────
    var jobProgress = document.createElement('div');
    jobProgress.className = 'job-progress hidden';
    var jobProgressTrack = document.createElement('div');
    jobProgressTrack.className = 'job-progress-track';
    var jobProgressFillEl = document.createElement('div');
    jobProgressFillEl.className = 'job-progress-fill';
    jobProgressTrack.appendChild(jobProgressFillEl);
    var jobProgressInfoEl = document.createElement('div');
    jobProgressInfoEl.className = 'job-progress-info';
    var jobProgressTextEl = document.createElement('span');
    jobProgressTextEl.className = 'job-progress-text';
    var jobProgressEtaEl = document.createElement('span');
    jobProgressEtaEl.className = 'job-progress-eta';
    jobProgressInfoEl.appendChild(jobProgressTextEl);
    jobProgressInfoEl.appendChild(jobProgressEtaEl);
    jobProgress.appendChild(jobProgressTrack);
    jobProgress.appendChild(jobProgressInfoEl);
    jobCard.appendChild(jobProgress);

    jobsContainer.appendChild(jobCard);
    refreshEmailButtons();
    addDestRowToJob(destListEl);
    renumberJobs();

    jobCard.addEventListener('click', function() {
        if (jobCard.isConnected) setSelectedJob(jobCard);
    });
    setSelectedJob(jobCard);
    refreshPreviewSoon();
}

function renumberJobs() {
    var cards = jobsContainer.querySelectorAll('.job-group');
    var count = cards.length;
    cards.forEach(function(card, idx) {
        var lbl = card.querySelector('.job-label');
        if (lbl) lbl.placeholder = count > 1 ? 'Job ' + (idx + 1) : 'Job';
        // Always available; on the only job it clears it (see addJob).
        var btn = card.querySelector('.job-remove-btn');
        if (btn) btn.title = count > 1 ? 'Remove this job' : 'Clear this job';
    });
}

// Returns [{src, dsts, copyAsSubfolder, hashAlgo, genCsv, genPdf, genHtml, genMhl, comment, location}]
function getJobs() {
    var result = [];
    jobsContainer.querySelectorAll('.job-group').forEach(function(card) {
        var srcEl       = card.querySelector('.job-src-input');
        var nameEl      = card.querySelector('.job-label');
        var subfolderEl = card.querySelector('.job-subfolder-chk');
        var hashSelEl   = card.querySelector('.job-hash-select');
        var csvEl       = card.querySelector('.job-chk-csv');
        var pdfEl       = card.querySelector('.job-chk-pdf');
        var htmlEl      = card.querySelector('.job-chk-html');
        var mhlEl       = card.querySelector('.job-chk-mhl');
        var src  = srcEl ? expandPath(srcEl.value.trim()) : '';
        var dsts = Array.from(card.querySelectorAll('.job-dest-list input[type="text"]'))
            .map(function(i) { return expandPath(i.value.trim()); })
            .filter(function(v) { return v.length > 0; });
        result.push({
            src:             src,
            dsts:            dsts,
            name:            nameEl ? nameEl.value.trim() : '',
            copyAsSubfolder: subfolderEl ? subfolderEl.checked : false,
            hashAlgo:        hashSelEl   ? hashSelEl.value     : 'none',
            genCsv:          csvEl       ? csvEl.checked       : false,
            genPdf:          pdfEl       ? pdfEl.checked       : false,
            genHtml:         htmlEl      ? htmlEl.checked      : false,
            genMhl:          mhlEl       ? (mhlEl.checked && !mhlEl.disabled) : false,
            comment:         card.dataset.comment     || '',
            mhl_comment:     card.dataset.mhl_comment || '',
            location:        card.dataset.location    || '',
            template:         card.dataset.template         || '',
            jobvars:          (function() { try { return JSON.parse(card.dataset.jobvars || '{}'); } catch(e) { return {}; } })(),
            checksumName:     card.dataset.checksumName     || '',
            reportName:       card.dataset.reportName       || '',
            reportSubfolder:  card.dataset.reportSubfolder  || '',
            columns:          jobColumns(card) || defaultColumns(),
            emailMarked:      card.dataset.email === '1',
        });
    });
    return result;
}

addJobBtn.addEventListener('click', function() { addJob(); });

// ── Copy event listeners ──────────────────────────────────────────────────────
var unlisteners = [];

async function registerListeners() {
    unlisteners.forEach(function(fn) { fn(); });
    unlisteners = [];

    unlisteners.push(await listen('copy-progress', function(event) {
        var activeCard = currentJobCard;
        if (activeCard) {
            var fraction = event.payload.fraction;
            var fill  = activeCard.querySelector('.job-progress-fill');
            var text  = activeCard.querySelector('.job-progress-text');
            var etaEl = activeCard.querySelector('.job-progress-eta');
            if (fill) fill.style.width = Math.round(fraction * 100) + '%';
            if (text) text.textContent = event.payload.label;
            if (etaEl) {
                // ETA is computed in Rust (phase-aware slowest-medium model) and
                // sent as eta_secs. It is null during warmup / scan / done — in
                // those cases we leave the field empty rather than guessing.
                var etaSecs = event.payload.eta_secs;
                if (fraction > 0.01 && fraction < 0.99 && etaSecs != null) {
                    etaEl.textContent = 'Remaining time: ' + formatEta(etaSecs);
                } else if (fraction >= 0.99) {
                    etaEl.textContent = '';
                }
            }
        }
    }));

    unlisteners.push(await listen('journal-updated', function() {
        refreshProjectState();
    }));

    unlisteners.push(await listen('copy-log', function(event) {
        appendLog(event.payload.line);
    }));

    unlisteners.push(await listen('copy-prompt', async function(event) {
        await showPrompt(event.payload.kind, event.payload.items || [], event.payload.conflict_items || null);
    }));

    unlisteners.push(await listen('copy-paused', function() {
        copyIsPaused = true;
        pauseBtn.disabled = false;
        pauseBtn.innerHTML = '<svg width="18" height="18"><use href="#ico-play"/></svg>';
        pauseBtn.title = 'Resume transfer';
    }));

    unlisteners.push(await listen('copy-resumed', function() {
        copyIsPaused = false;
        pauseBtn.disabled = false;
        pauseBtn.innerHTML = '<svg width="18" height="18"><use href="#ico-pause"/></svg>';
        pauseBtn.title = 'Pause transfer';
    }));
}

// ── Launch copy ───────────────────────────────────────────────────────────────

// runJob starts one copy operation and resolves when copy-done fires.
async function runJob(job) {
    return new Promise(async function(resolve) {
        var unlisten = await listen('copy-done', function(event) {
            unlisten();
            // The engine has already written the summary to the log.
            resolve({ ok: event.payload.ok, summary: event.payload.summary, logged: true });
        });

        try {
            var srcBase = (job.src || '').replace(/\\/g, '/').replace(/\/+$/, '').split('/').pop() || '';
            await invoke('start_copy', {
                args: {
                    src:               job.src,
                    destinations:      job.dsts,
                    hash_algo:         job.hashAlgo  || 'none',
                    gen_csv:           job.genCsv    || false,
                    gen_pdf:           job.genPdf    || false,
                    gen_html:          job.genHtml   || false,
                    gen_mhl:           job.genMhl    || false,
                    copy_as_subfolder: job.copyAsSubfolder || false,
                    comment:           job.comment      || '',
                    mhl_comment:       job.mhl_comment  || '',
                    location:          job.location     || '',
                    open_dest:         false,
                    checksum_name_override: resolveNameTemplate(job.checksumName    || '', srcBase),
                    report_name_override:   resolveNameTemplate(job.reportName      || '', srcBase),
                    report_subfolder:       resolveNameTemplate(job.reportSubfolder || '', srcBase),
                    report_columns:    job.columns || null,
                    journal_label:     job.name || '',
                    journal_camera:    (job.jobvars && (job.jobvars.camera || job.jobvars.cam)) || '',
                    email:             jobEmailMode(job),
                }
            });
        } catch(e) {
            unlisten();
            resolve({ ok: false, summary: 'Error: ' + e, logged: false });
        }
    });
}

async function launchCopy() {
    userCancelledQueue = false;
    var cards = Array.prototype.slice.call(jobsContainer.querySelectorAll('.job-group'));
    var jobs  = getJobs();   // parallel to `cards` by index

    // ── Decide which jobs to run (skip already-done ones on request) ──────────
    var allIdx  = jobs.map(function(_, i) { return i; });
    var doneIdx = allIdx.filter(function(i) { return cards[i] && cards[i].dataset.status === 'done'; });
    var runSet  = allIdx;

    if (doneIdx.length > 0) {
        var choice = await showChoice(
            'Some jobs are already done.',
            doneIdx.length + ' of ' + jobs.length + ' job(s) are marked as done.\n\n' +
            'Choose to re-run everything, or only the jobs that are not done yet.',
            [
                { label: 'Cancel',                 value: null },
                { label: 'Start undone jobs only', value: 'undone' },
                { label: 'Start all jobs',         value: 'all', kind: 'suggested' },
            ]);
        if (choice === null) return;
        if (choice === 'all') {
            cards.forEach(function(c) { setJobStatus(c, 'idle'); });
            runSet = allIdx;
        } else {
            runSet = allIdx.filter(function(i) { return cards[i].dataset.status !== 'done'; });
        }
    }

    if (runSet.length === 0) {
        statusLabel.textContent = 'Nothing to run — all jobs are already done.';
        statusLabel.className = '';
        return;
    }

    var multi = runSet.length > 1;

    // ── Validate the jobs we are about to run ─────────────────────────────────
    for (var s = 0; s < runSet.length; s++) {
        var i = runSet[s];
        var prefix = (jobs.length > 1) ? 'Job ' + (i + 1) + ': p' : 'P';
        if (!jobs[i].src)         { alert(prefix + 'lease choose a source directory.'); return; }
        if (!jobs[i].dsts.length) { alert(prefix + 'lease add at least one destination.'); return; }
    }

    // Resolve per-job folder templates for the jobs we run: rewrite each
    // destination to root + '/' + <resolved template>. The copy engine then
    // builds the full hierarchy via create_dir_all — no backend change needed.
    for (var s = 0; s < runSet.length; s++) {
        var i = runSet[s];
        var res = resolveTemplate(jobs[i]);
        if (res.bad && res.bad.length) {
            var jp = (jobs.length > 1) ? 'Job ' + (i + 1) + ': ' : '';
            alert(jp + 'the folder template has unresolved tokens: ' + res.bad.join(', ') +
                  '\n\nFix it in the job structure popup or in Settings → Structure.');
            return;
        }
        if (res.path) {
            jobs[i].dsts = jobs[i].dsts.map(function(d) { return joinPath(d, res.path); });
        }
        // The folders this run copies to (the Resolve window offers them).
        var base = (jobs[i].src || '').replace(/\\/g, '/').replace(/\/+$/, '').split('/').pop() || '';
        cards[i].dataset.copied = JSON.stringify(jobs[i].dsts.map(function(d) {
            return jobs[i].copyAsSubfolder && base ? joinPath(d, base) : d;
        }));
    }

    setCopyInProgress(true);
    currentJobIndex = -1;
    statusLabel.textContent = '';
    statusLabel.className   = '';
    clearLog();

    // Reset progress bars and status for the jobs we will run.
    runSet.forEach(function(idx) {
        setJobStatus(cards[idx], 'idle');
        var p = cards[idx] ? cards[idx].querySelector('.job-progress') : null;
        if (!p) return;
        p.classList.add('hidden');
        var f = p.querySelector('.job-progress-fill');
        var t = p.querySelector('.job-progress-text');
        var e = p.querySelector('.job-progress-eta');
        if (f) {
            f.style.transition = 'none';
            f.style.width = '0%';
            f.classList.remove('job-progress-done', 'job-progress-error');
            void f.offsetWidth;
            f.style.transition = '';
        }
        if (t) t.textContent = '';
        if (e) e.textContent = '';
    });

    await registerListeners();
    invoke('email_batch', { action: 'clear' }).catch(function() {});

    var allOk       = true;
    var lastSummary = '';

    for (var s = 0; s < runSet.length; s++) {
        var i   = runSet[s];
        var job = jobs[i];
        var jobCard   = cards[i];   // captured at queue start, see setJobsLocked
        var jobProgEl = jobCard ? jobCard.querySelector('.job-progress') : null;

        copyJobStartTime = null;
        currentJobIndex = i;
        currentJobCard  = jobCard;
        setJobStatus(jobCard, 'running');

        if (jobProgEl) {
            jobProgEl.classList.remove('hidden');
            jobProgEl.querySelector('.job-progress-fill').style.width = '0%';
            jobProgEl.querySelector('.job-progress-fill').classList.remove('job-progress-error');
            jobProgEl.querySelector('.job-progress-text').textContent = 'Starting…';
            var etaSpan = jobProgEl.querySelector('.job-progress-eta');
            if (etaSpan) etaSpan.textContent = '';
        }

        if (multi) {
            currentJobPrefix = 'Job ' + (s + 1) + '/' + runSet.length;
            appendLog('\n── ' + currentJobPrefix + ' — ' + job.src + '\n');
        }

        var result = await runJob(job);

        setJobStatus(jobCard, result.ok ? 'done' : 'failed');
        if (jobProgEl) {
            var fill = jobProgEl.querySelector('.job-progress-fill');
            fill.style.width = '100%';
            if (result.ok) fill.classList.add('job-progress-done');
            else           fill.classList.add('job-progress-error');
            jobProgEl.querySelector('.job-progress-text').textContent = result.summary || (result.ok ? 'Done' : 'Error');
            var doneEta = jobProgEl.querySelector('.job-progress-eta');
            if (doneEta) doneEta.textContent = '';
        }

        if (!result.ok) allOk = false;
        lastSummary = result.summary;
        queuePlannedSend(jobCard, result.ok);

        // Only a summary the engine did not log itself (start_copy refused).
        if (!result.logged) {
            appendLog('✖  ' + result.summary + '\n');
            logView.scrollTop = logView.scrollHeight;
        }

        if (userCancelledQueue) break;
    }

    userCancelledQueue = false;
    currentJobPrefix   = '';
    // The queue's paper plane: one email for every job that ended.
    invoke('email_batch', { action: 'send' }).catch(function() {});
    unlisteners.forEach(function(fn) { fn(); });
    unlisteners = [];

    statusLabel.textContent = multi
        ? (allOk ? 'All ' + runSet.length + ' jobs completed successfully.' : 'Queue finished with errors — check log.')
        : lastSummary;
    statusLabel.className = allOk ? 'success' : 'error';
    currentJobCard = null;
    setCopyInProgress(false);

    // Auto-save log
    try {
        var logPath = await invoke('save_log', { content: logLines.join('') });
        appendLog('\nLog saved: ' + logPath + '\n');
        logView.scrollTop = logView.scrollHeight;
    } catch(e) {
        console.warn('save_log failed:', e);
    }

    // System notification
    try {
        await invoke('send_notification', {
            title: 'Bartleby',
            body:  statusLabel.textContent
        });
    } catch(e) {
        console.warn('Notification failed:', e);
    }

    // Open destinations (setting stored in currentSettings.open_dest)
    if (allOk && currentSettings && currentSettings.open_dest) {
        var allDsts = [];
        runSet.forEach(function(i) { allDsts = allDsts.concat(jobs[i].dsts); });
        var uniqueDsts = allDsts.filter(function(d, idx) { return allDsts.indexOf(d) === idx; });
        if (uniqueDsts.length > 0) {
            try { await invoke('open_destinations', { paths: uniqueDsts }); }
            catch(e) { console.error('open_destinations:', e); }
        }
    }
}

copyBtn.addEventListener('click', function() { launchCopy(); });

pauseBtn.addEventListener('click', async function() {
    if (!copyIsPaused) {
        pauseBtn.disabled = true;
        try { await invoke('pause_copy'); } catch(e) {}
    } else {
        pauseBtn.disabled = true;
        try { await invoke('resume_copy'); } catch(e) {}
    }
});

cancelBtn.addEventListener('click', async function() {
    var ok = await confirmDialog(
        'Cancel copy',
        'A copy is in progress. Cancel it?\n\nNothing already copied is deleted, but the current transfer will stop.',
        'Cancel copy', 'Keep copying', true);
    if (!ok || !copyInProgress) return;
    cancelBtn.disabled = true;
    pauseBtn.disabled  = true;
    userCancelledQueue = true;
    try { await invoke('cancel_copy'); } catch(e) {}
});

// ── Warn before quitting while a copy is running ───────────────────────────────
// The Rust main-window CloseRequested handler vetoes the close and emits this
// event; we decide here whether to quit (always via the quit_app command).
(async function setupCloseGuard() {
    try {
        await listen('app-close-requested', async function() {
            // Before the copy question, whose "Quit" cancels the copy.
            if (settingsDirty()) {
                var quit = await confirmDialog(
                    'Quit Bartleby?',
                    'The settings window has changes that are not saved.',
                    'Quit without saving', 'Stay', true);
                if (!quit) return;
            }
            if (copyInProgress) {
                var ok = await confirmDialog(
                    'Quit Bartleby?',
                    'A copy is still in progress. Quitting now will cancel it.\n\nNothing already copied is deleted.',
                    'Quit', 'Stay', true);
                if (!ok) return;
                userCancelledQueue = true;
                try { await invoke('cancel_copy'); } catch(e) {}
            }
            try { await invoke('quit_app'); } catch(e) {}
        });
    } catch(e) { console.warn('close guard setup failed:', e); }
})();

// ── Prompt modal ──────────────────────────────────────────────────────────────
var promptOverlay = document.getElementById('prompt-overlay');

function showPrompt(kind, items, conflictItems) {
    return new Promise(function(resolve) {
        var title   = document.getElementById('prompt-title');
        var message = document.getElementById('prompt-message');
        var btnRow  = document.getElementById('prompt-btn-row');
        btnRow.innerHTML = '';
        message.innerHTML = '';
        message.removeAttribute('style');
        title.innerHTML = '';
        title.style.position = '';
        title.style.zIndex   = '';

        if (kind === 'non_empty') {
            title.textContent = 'Non-empty destination';
            message.textContent =
                'The following destination(s) already contain files:\n\n' +
                items.join('\n') + '\n\n' +
                'Nothing will be deleted. You are about to copy new files alongside the existing ones. Continue?';
            addPromptBtn(btnRow, 'Cancel',   'cancel',   false, false, resolve);
            addPromptBtn(btnRow, 'Continue', 'continue', true,  false, resolve);
        } else {
            title.textContent = 'File conflicts detected';
            title.style.position = 'relative';
            title.style.zIndex   = '10';

            var helpBtn = document.createElement('button');
            helpBtn.className = 'conflict-help-btn';
            helpBtn.setAttribute('aria-label', 'Help');
            helpBtn.innerHTML = '<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"><circle cx="12" cy="12" r="10"/><path d="M9.09 9a3 3 0 0 1 5.83 1c0 2-3 3-3 3"/><path d="M12 17h.01"/></svg>';

            var helpPopover = document.createElement('div');
            helpPopover.className = 'conflict-help-popover hidden';
            helpPopover.innerHTML =
                '<dl>' +
                '<dt>Cancel</dt>' +
                '<dd>Abort the copy entirely. Nothing is written to any destination.</dd>' +
                '<dt>Skip and keep</dt>' +
                '<dd>Identical files (same size &amp; date) are skipped. Differing files: the existing destination copy is renamed <em>_conflict_01</em>, then the source file is copied normally and can be verified.</dd>' +
                '<dt>Skip and replace</dt>' +
                '<dd>Identical files (same size &amp; date) are skipped. Files that differ are overwritten with the source version.</dd>' +
                '<dt>Replace all</dt>' +
                '<dd>All conflicting files are overwritten with the source, regardless of size or date.</dd>' +
                '</dl>';
            helpBtn.appendChild(helpPopover);

            var helpPinned = false;
            helpBtn.addEventListener('mouseenter', function() {
                helpPopover.classList.remove('hidden');
            });
            helpBtn.addEventListener('mouseleave', function() {
                if (!helpPinned) helpPopover.classList.add('hidden');
            });
            helpBtn.addEventListener('click', function(e) {
                e.stopPropagation();
                helpPinned = !helpPinned;
                helpPopover.classList.toggle('hidden', !helpPinned);
                helpPopover.classList.toggle('pinned', helpPinned);
            });
            document.addEventListener('click', function closeHelp() {
                helpPinned = false;
                helpPopover.classList.add('hidden');
                helpPopover.classList.remove('pinned');
                document.removeEventListener('click', closeHelp);
            });

            title.appendChild(helpBtn);

            message.style.background   = 'none';
            message.style.padding      = '0';
            message.style.maxHeight    = 'none';
            message.style.whiteSpace   = 'normal';
            message.style.borderRadius = '0';

            var countEl = document.createElement('p');
            countEl.style.cssText = 'margin:0 0 8px; font-size:12px; color:var(--text-dim)';
            countEl.textContent = (conflictItems || []).length + ' file(s) already exist in one or more destinations.';
            message.appendChild(countEl);

            var wrap  = document.createElement('div');
            wrap.className = 'conflict-table-wrap';
            var table = document.createElement('table');
            table.className = 'conflict-table';

            var thead = document.createElement('thead');
            var hrow  = document.createElement('tr');
            ['File', 'Size', 'Date'].forEach(function(col) {
                var th = document.createElement('th');
                th.textContent = col;
                hrow.appendChild(th);
            });
            thead.appendChild(hrow);
            table.appendChild(thead);

            var tbody = document.createElement('tbody');
            (conflictItems || []).forEach(function(item) {
                var tr = document.createElement('tr');

                var tdFile = document.createElement('td');
                tdFile.className   = 'conflict-filename';
                tdFile.textContent = item.rel_path;
                tr.appendChild(tdFile);

                var tdSize = document.createElement('td');
                tdSize.className   = 'conflict-status ' + (item.size_match ? 'match-ok' : 'match-fail');
                tdSize.textContent = item.size_match ? '✓' : '✗';
                tr.appendChild(tdSize);

                var tdDate = document.createElement('td');
                tdDate.className   = 'conflict-status ' + (item.date_match ? 'match-ok' : 'match-fail');
                tdDate.textContent = item.date_match ? '✓' : '✗';
                tr.appendChild(tdDate);

                tbody.appendChild(tr);
            });
            table.appendChild(tbody);
            wrap.appendChild(table);
            message.appendChild(wrap);

            addPromptBtn(btnRow, 'Cancel',           'cancel',    false, false, resolve);
            addPromptBtn(btnRow, 'Skip and keep',    'skip_keep', false, false, resolve);
            addPromptBtn(btnRow, 'Skip and replace', 'skip',      true,  false, resolve);
            addPromptBtn(btnRow, 'Replace all',      'continue',  true,  true,  resolve);
        }
        promptOverlay.classList.remove('hidden');
    });
}

function addPromptBtn(row, label, reply, suggested, danger, resolve) {
    var btn = document.createElement('button');
    btn.className = 'action-btn' + (suggested ? ' suggested' : '') + (danger ? ' danger' : '');
    btn.textContent = label;
    btn.addEventListener('click', async function() {
        promptOverlay.classList.add('hidden');
        try { await invoke('prompt_reply', { reply: reply }); } catch(e) {}
        resolve(reply);
    });
    row.appendChild(btn);
}

// ── Projects ──────────────────────────────────────────────────────────────────
// A project is a film (project.rs): its own report header, variables, presets,
// report defaults and shooting day, plus a journal of every copy. Rust swaps
// the project's settings in and out; here we only re-read them (loadSettings).
var projectState = null;   // get_project_state(), null without a project
var pjSelectedId = null;   // selected row in the project list

function fmtBytes(b) {
    if (!b) return '0 GB';
    return b >= 1e12 ? (b / 1e12).toFixed(2) + ' TB' : (b / 1e9).toFixed(1) + ' GB';
}

function fmtSpan(secs) {
    secs = Math.round(secs || 0);
    var h = Math.floor(secs / 3600), m = Math.floor(secs % 3600 / 60), s = secs % 60;
    return h + ':' + (m < 10 ? '0' : '') + m + ':' + (s < 10 ? '0' : '') + s;
}

// "J09" → "J10", "Day 9" → "Day 10"; null without a trailing number
// (same rule as project::next_day).
function nextShootDay(day) {
    var m = /^(.*?)(\d+)$/.exec(day || '');
    if (!m) return null;
    var n = String(parseInt(m[2], 10) + 1);
    while (n.length < m[2].length) n = '0' + n;
    return m[1] + n;
}

function updateProjectButton() {
    var btn   = document.getElementById('project-btn');
    var label = document.getElementById('project-btn-label');
    if (projectState) {
        var day = projectState.current_day;
        label.textContent = projectState.name + (day ? ' · ' + day : '');
        btn.title = 'Project: ' + projectState.name + (day ? ' — shooting day ' + day : '');
        btn.classList.remove('none');
    } else {
        label.textContent = 'No project';
        btn.title = 'Projects';
        btn.classList.add('none');
    }
}

async function refreshProjectState() {
    try { projectState = await invoke('get_project_state'); } catch(e) { projectState = null; }
    updateProjectButton();
    var overlay = document.getElementById('project-overlay');
    if (!overlay.classList.contains('hidden') &&
        !document.getElementById('pj-view-current').classList.contains('hidden')) {
        renderProjectCurrent();
    }
}

async function openProject(id) {
    try {
        projectState = await invoke('open_project', { id: id });
    } catch(e) {
        alert('The project could not be opened: ' + e);
        return false;
    }
    await loadSettings();
    updateProjectButton();
    refreshPreviewSoon();
    await askShootingDay();
    return true;
}

async function createProject(name) {
    try {
        projectState = await invoke('create_project', { name: name });
    } catch(e) {
        alert('The project could not be created: ' + e);
        return false;
    }
    await loadSettings();
    updateProjectButton();
    refreshPreviewSoon();
    await askShootingDay();
    return true;
}

async function closeProject() {
    try {
        await invoke('close_project');
    } catch(e) {
        alert('The project could not be closed: ' + e);
        return false;
    }
    projectState = null;
    await loadSettings();
    updateProjectButton();
    refreshPreviewSoon();
    return true;
}

async function setShootDay(day) {
    if (!currentSettings) return;
    currentSettings.folder_shoot_day = (day || '').trim();
    await persistSettings();
    refreshPreviewSoon();
    await refreshProjectState();
}

// Asked when a project opens: no day yet, or the current day already has
// copies from an earlier date (Rust suggests the next one). A night shoot
// past midnight keeps its day with "Keep".
function askShootingDay() {
    return new Promise(function(resolve) {
        if (!projectState) { resolve(); return; }
        var cur = projectState.current_day || '';
        var sug = projectState.suggested_day || '';
        if (cur && sug === cur) { resolve(); return; }

        var overlay = document.getElementById('day-overlay');
        var input   = document.getElementById('day-input');
        var keepBtn = document.getElementById('day-keep');
        document.getElementById('day-message').textContent = cur
            ? 'The copies of ' + cur + ' were made on an earlier date. Is this a new shooting day?'
            : 'Which shooting day is it? It is written with each copy in the journal, and used by %day.';
        input.value = sug || cur;
        keepBtn.textContent = cur ? 'Keep ' + cur : 'Later';

        function close(value) {
            overlay.classList.add('hidden');
            document.removeEventListener('keydown', onKey, true);
            document.getElementById('day-ok').onclick = null;
            keepBtn.onclick = null;
            if (value !== null && value.trim() !== cur) {
                setShootDay(value).then(resolve);
            } else {
                resolve();
            }
        }
        function onKey(e) {
            if (e.key === 'Escape') { e.stopPropagation(); close(null); }
            else if (e.key === 'Enter') { e.preventDefault(); close(input.value); }
        }
        document.getElementById('day-ok').onclick = function() { close(input.value); };
        keepBtn.onclick = function() { close(null); };
        document.addEventListener('keydown', onKey, true);
        overlay.classList.remove('hidden');
        input.focus();
        input.select();
    });
}

function showProjectWindow(view) {
    var current = view !== 'list' && projectState;
    document.getElementById('pj-view-current').classList.toggle('hidden', !current);
    document.getElementById('pj-view-list').classList.toggle('hidden', !!current);
    document.getElementById('project-overlay').classList.remove('hidden');
    if (current) renderProjectCurrent(); else renderProjectList();
}

function hideProjectWindow() {
    document.getElementById('project-overlay').classList.add('hidden');
}

function renderProjectCurrent() {
    var p = projectState;
    if (!p) { showProjectWindow('list'); return; }
    document.getElementById('pj-name').textContent = p.name;
    var dayEl = document.getElementById('pj-day');
    if (document.activeElement !== dayEl) dayEl.value = p.current_day || '';

    var box = document.getElementById('pj-days');
    if (!p.days.length) {
        box.innerHTML = '<div class="pj-empty">No copy yet. Every copy made while this project is open is written here.</div>';
        return;
    }
    var tot = { cards: 0, files: 0, bytes: 0, clips: 0, footage: 0, issues: 0 };
    var rows = p.days.map(function(d) {
        tot.cards += d.cards; tot.files += d.files; tot.bytes += d.bytes;
        tot.clips += d.clips; tot.footage += d.footage_secs; tot.issues += d.issues;
        return '<tr' + (d.day === p.current_day ? ' class="pj-current"' : '') + '>' +
            '<td>' + escHtml(d.day || '—') + '</td>' +
            '<td>' + escHtml(d.dates[0] || '') + '</td>' +
            '<td>' + d.cards + '</td>' +
            '<td>' + d.files + '</td>' +
            '<td>' + fmtBytes(d.bytes) + '</td>' +
            '<td>' + d.clips + '</td>' +
            '<td>' + fmtSpan(d.footage_secs) + '</td>' +
            '<td' + (d.issues ? ' class="pj-issues"' : '') + '>' + d.issues + '</td></tr>';
    });
    box.innerHTML = '<table><thead><tr><th>Day</th><th>Date</th><th>Cards</th><th>Files</th>' +
        '<th>Size</th><th>Clips</th><th>Footage</th><th>Issues</th></tr></thead><tbody>' +
        rows.join('') +
        '<tr class="pj-total"><td>Total</td><td>' + p.days.length + ' day(s)</td><td>' + tot.cards +
        '</td><td>' + tot.files + '</td><td>' + fmtBytes(tot.bytes) + '</td><td>' + tot.clips +
        '</td><td>' + fmtSpan(tot.footage) + '</td><td' + (tot.issues ? ' class="pj-issues"' : '') + '>' +
        tot.issues + '</td></tr></tbody></table>';
}

async function renderProjectList() {
    var list = [];
    try { list = await invoke('list_projects'); } catch(e) {}
    var box = document.getElementById('pj-list');
    var ids = list.map(function(p) { return p.id; });
    if (ids.indexOf(pjSelectedId) < 0) {
        var pref = projectState ? projectState.id : (currentSettings && currentSettings.last_project);
        pjSelectedId = ids.indexOf(pref) >= 0 ? pref : (ids[0] || null);
    }
    box.innerHTML = '';
    if (!list.length) {
        box.innerHTML = '<div class="pj-empty">No project yet. Create one below.</div>';
    }
    list.forEach(function(p) {
        var item = document.createElement('button');
        item.className = 'pj-item' + (p.id === pjSelectedId ? ' selected' : '');
        item.dataset.id = p.id;
        var meta = [];
        if (p.day) meta.push(p.day);
        meta.push(p.jobs + (p.jobs === 1 ? ' copy' : ' copies'));
        if (p.last_opened) meta.push('opened ' + p.last_opened.slice(0, 10));
        if (projectState && projectState.id === p.id) meta.unshift('open');
        item.innerHTML = '<span class="pj-item-name"></span><span class="pj-item-meta"></span>';
        item.querySelector('.pj-item-name').textContent = p.name;
        item.querySelector('.pj-item-meta').textContent = meta.join(' · ');
        item.addEventListener('click', function() { selectProjectItem(p.id); });
        item.addEventListener('dblclick', function() { selectProjectItem(p.id); projectOpenSelected(); });
        box.appendChild(item);
    });
    document.getElementById('pj-without').textContent = projectState ? 'Close project' : 'Work without a project';
    document.getElementById('pj-prompt').checked = !currentSettings || currentSettings.project_prompt !== false;
    updateProjectOpenBtn();
}

function selectProjectItem(id) {
    pjSelectedId = id;
    document.querySelectorAll('#pj-list .pj-item').forEach(function(el) {
        el.classList.toggle('selected', el.dataset.id === id);
    });
    updateProjectOpenBtn();
}

function updateProjectOpenBtn() {
    var btn = document.getElementById('pj-open');
    btn.disabled = !pjSelectedId;
    btn.textContent = projectState && projectState.id === pjSelectedId ? 'Back to project' : 'Open';
}

async function projectOpenSelected() {
    if (!pjSelectedId) return;
    if (projectState && projectState.id === pjSelectedId) { showProjectWindow('current'); return; }
    hideProjectWindow();
    if (!await openProject(pjSelectedId)) showProjectWindow('list');
}

// At launch: the project list, or straight into the last project when the
// list is turned off.
async function initProjects() {
    updateProjectButton();
    if (!currentSettings) return;
    if (currentSettings.project_prompt !== false) { showProjectWindow('list'); return; }
    if (currentSettings.last_project) await openProject(currentSettings.last_project);
}

document.getElementById('project-btn').addEventListener('click', function() {
    showProjectWindow(projectState ? 'current' : 'list');
});
document.getElementById('pj-done').addEventListener('click', hideProjectWindow);
document.getElementById('pj-switch').addEventListener('click', function() { showProjectWindow('list'); });
document.getElementById('pj-folder').addEventListener('click', function() {
    if (projectState) invoke('open_path', { path: projectState.dir }).catch(function(e) { alert(e); });
});
document.getElementById('pj-day').addEventListener('change', function() { setShootDay(this.value); });
document.getElementById('pj-day').addEventListener('keydown', function(e) {
    if (e.key === 'Enter') { e.preventDefault(); this.blur(); }
});
document.getElementById('pj-day-next').addEventListener('click', function() {
    var input = document.getElementById('pj-day');
    var next = nextShootDay(input.value.trim());
    if (!next) { input.focus(); return; }
    input.value = next;
    setShootDay(next);
});

document.getElementById('pj-export').addEventListener('click', async function() {
    if (!projectState) return;
    var date = new Date();
    var stamp = date.getFullYear() + '-' + String(date.getMonth() + 1).padStart(2, '0') + '-' +
                String(date.getDate()).padStart(2, '0');
    var file = sanitizeSegment(projectState.name + '_journal_' + stamp) + '.xlsx';
    var path = await window.__TAURI__.dialog.save({
        defaultPath: homeDir ? homeDir + '/' + file : file,
        filters: [{ name: 'Excel workbook', extensions: ['xlsx'] }],
    });
    if (!path) return;
    if (!/\.xlsx$/i.test(path)) path += '.xlsx';
    try {
        await invoke('export_project_journal', { path: path });
    } catch(e) {
        alert('The journal could not be exported: ' + e);
        return;
    }
    var v = await showChoice('Journal exported', path, [
        { label: 'Show in file manager', value: 'show' },
        { label: 'OK', value: 'ok', kind: 'suggested' },
    ]);
    if (v === 'show') invoke('reveal_path', { path: path }).catch(function() {});
});

document.getElementById('pj-open').addEventListener('click', projectOpenSelected);
document.getElementById('pj-without').addEventListener('click', async function() {
    if (projectState && !await closeProject()) return;
    hideProjectWindow();
});
document.getElementById('pj-create').addEventListener('click', async function() {
    var input = document.getElementById('pj-new-name');
    var name = input.value.trim();
    if (!name) { input.focus(); return; }
    hideProjectWindow();
    if (await createProject(name)) { input.value = ''; } else { showProjectWindow('list'); }
});
document.getElementById('pj-new-name').addEventListener('keydown', function(e) {
    if (e.key === 'Enter') { e.preventDefault(); document.getElementById('pj-create').click(); }
});
document.getElementById('pj-prompt').addEventListener('change', function() {
    if (!currentSettings) return;
    currentSettings.project_prompt = this.checked;
    persistSettings();
});
document.getElementById('pj-list').addEventListener('keydown', function(e) {
    var items = Array.from(this.querySelectorAll('.pj-item'));
    var i = items.findIndex(function(el) { return el.dataset.id === pjSelectedId; });
    if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        e.preventDefault();
        var next = items[Math.max(0, Math.min(items.length - 1, i + (e.key === 'ArrowDown' ? 1 : -1)))];
        if (next) { selectProjectItem(next.dataset.id); next.scrollIntoView({ block: 'nearest' }); }
    } else if (e.key === 'Enter') {
        e.preventDefault();
        projectOpenSelected();
    }
});
// Escape closes the window; at launch that means working without a project.
document.addEventListener('keydown', function(e) {
    if (e.key !== 'Escape') return;
    if (document.getElementById('project-overlay').classList.contains('hidden')) return;
    if (!document.getElementById('confirm-overlay').classList.contains('hidden')) return;
    hideProjectWindow();
});

// ── Excel sheets (per project) ────────────────────────────────────────────────
// The sheets of the journal export, in order, each with a kind and its
// columns. The kinds and their column catalogues come from Rust
// (project::sheet_kinds); the choice is kept in the project-scoped setting
// excel_sheets ([] = one "Journal" sheet with the default columns; a sheet's
// [] columns = its kind's defaults). Nothing is written before Save.
var xlKinds = null;   // [{kind, title, description, columns: [{id, title, default}], defaults: [ids]}]
var xlDraft = null;   // [{name, kind, rows: [{id, title, on}]}] in display order
var xlSel   = 0;      // selected sheet

function xlKind(kind) {
    return xlKinds.find(function(k) { return k.kind === kind; }) || xlKinds[0];
}

// Chosen columns first, in their order, then the others in catalogue order.
function xlRows(kind, chosen) {
    var k = xlKind(kind);
    var ids = (chosen || []).filter(function(id, i, a) {
        return a.indexOf(id) === i && k.columns.some(function(c) { return c.id === id; });
    });
    if (!ids.length) ids = k.defaults.slice();
    var rows = ids.map(function(id) {
        var c = k.columns.find(function(x) { return x.id === id; });
        return { id: id, title: c.title, on: true };
    });
    k.columns.forEach(function(c) {
        if (ids.indexOf(c.id) < 0) rows.push({ id: c.id, title: c.title, on: false });
    });
    return rows;
}

function xlChosen(sheet) {
    var ids = sheet.rows.filter(function(r) { return r.on; }).map(function(r) { return r.id; });
    // The default set is stored as [] so it follows future defaults.
    return ids.join() === xlKind(sheet.kind).defaults.join() ? [] : ids;
}

function xlMoveButtons(list, i, onMove, extra) {
    var out = [];
    [['up', -1, 'Move up'], ['down', 1, 'Move down']].forEach(function(m) {
        var b = document.createElement('button');
        b.className = 'xl-move ' + m[0];
        b.title = m[2];
        b.innerHTML = '<svg><use href="#ico-chevron-right"/></svg>';
        var j = i + m[1];
        b.disabled = j < 0 || j >= list.length;
        b.addEventListener('click', function(e) {
            e.stopPropagation();
            var t = list[i]; list[i] = list[j]; list[j] = t;
            onMove(i, j);
        });
        out.push(b);
    });
    return out;
}

function xlRenderSheets() {
    var box = document.getElementById('xl-sheets');
    box.innerHTML = '';
    xlDraft.forEach(function(sh, i) {
        var row = document.createElement('div');
        row.className = 'xl-row xl-sheet-row' + (i === xlSel ? ' selected' : '');
        var label = document.createElement('div');
        label.className = 'xl-sheet-label';
        label.innerHTML = '<span class="xl-sheet-name"></span><span class="xl-sheet-kind"></span>';
        label.firstChild.textContent = sh.name || xlKind(sh.kind).title;
        label.lastChild.textContent = xlKind(sh.kind).title;
        row.appendChild(label);
        row.addEventListener('click', function() { xlSel = i; xlRenderAll(); });
        xlMoveButtons(xlDraft, i, function(a, b) {
            if (xlSel === a) xlSel = b; else if (xlSel === b) xlSel = a;
            xlRenderAll();
        }).forEach(function(b) { row.appendChild(b); });
        var del = document.createElement('button');
        del.className = 'xl-move del';
        del.title = 'Remove this sheet';
        del.innerHTML = '<svg><use href="#ico-close"/></svg>';
        del.disabled = xlDraft.length < 2;   // a workbook keeps one sheet
        del.addEventListener('click', function(e) {
            e.stopPropagation();
            xlDraft.splice(i, 1);
            if (xlSel >= xlDraft.length) xlSel = xlDraft.length - 1;
            else if (xlSel > i) xlSel--;
            xlRenderAll();
        });
        row.appendChild(del);
        box.appendChild(row);
    });
}

function xlRenderCols() {
    var sh = xlDraft[xlSel];
    var nameEl = document.getElementById('xl-name');
    if (document.activeElement !== nameEl) nameEl.value = sh.name;
    document.getElementById('xl-kind-desc').textContent = xlKind(sh.kind).description;
    var box = document.getElementById('xl-cols');
    box.innerHTML = '';
    var rows = sh.rows;
    rows.forEach(function(r, i) {
        var row = document.createElement('div');
        row.className = 'xl-row' + (r.on ? '' : ' off');
        var lbl = makeJobToggle('xl-chk', r.title, r.on);
        lbl.querySelector('input').addEventListener('change', function() {
            r.on = this.checked;
            if (!rows.some(function(x) { return x.on; })) { r.on = true; this.checked = true; return; } // keep one
            xlRenderCols();
        });
        row.appendChild(lbl);
        xlMoveButtons(rows, i, function(a, b) {
            xlRenderCols();
            var dir = b > a ? 'down' : 'up';
            var again = document.querySelectorAll('#xl-cols .xl-row')[b];
            var same = again && again.querySelector('.xl-move.' + dir);
            if (same && !same.disabled) same.focus();
        }).forEach(function(b) { row.appendChild(b); });
        box.appendChild(row);
    });
}

function xlRenderAll() {
    xlRenderSheets();
    xlRenderCols();
}

async function openExcelSheets() {
    if (!xlKinds) {
        try { xlKinds = await invoke('excel_sheet_kinds'); } catch(e) { alert(e); return; }
        var sel = document.getElementById('xl-add-kind');
        sel.innerHTML = '';
        xlKinds.forEach(function(k) {
            var o = document.createElement('option');
            o.value = k.kind;
            o.textContent = k.title;
            sel.appendChild(o);
        });
    }
    var saved = (currentSettings && currentSettings.excel_sheets) || [];
    saved = saved.filter(function(s) { return xlKinds.some(function(k) { return k.kind === s.kind; }); });
    if (!saved.length) saved = [{ name: 'Journal', kind: 'journal', columns: [] }];
    xlDraft = saved.map(function(s) { return { name: s.name || '', kind: s.kind, rows: xlRows(s.kind, s.columns) }; });
    xlSel = 0;
    xlRenderAll();
    document.getElementById('excel-overlay').classList.remove('hidden');
}

function closeExcelSheets() {
    document.getElementById('excel-overlay').classList.add('hidden');
}

document.getElementById('pj-columns').addEventListener('click', openExcelSheets);
document.getElementById('xl-cancel').addEventListener('click', closeExcelSheets);
document.getElementById('xl-name').addEventListener('input', function() {
    xlDraft[xlSel].name = this.value;
    var el = document.querySelectorAll('#xl-sheets .xl-sheet-name')[xlSel];
    if (el) el.textContent = this.value || xlKind(xlDraft[xlSel].kind).title;
});
document.getElementById('xl-add').addEventListener('click', function() {
    var kind = document.getElementById('xl-add-kind').value;
    xlDraft.push({ name: xlKind(kind).title, kind: kind, rows: xlRows(kind, []) });
    xlSel = xlDraft.length - 1;
    xlRenderAll();
    var name = document.getElementById('xl-name');
    name.focus();
    name.select();
});
document.getElementById('xl-reset').addEventListener('click', function() {
    var sh = xlDraft[xlSel];
    sh.rows = xlRows(sh.kind, []);
    xlRenderCols();
});
document.getElementById('xl-save').addEventListener('click', async function() {
    if (!currentSettings) { closeExcelSheets(); return; }
    var sheets = xlDraft.map(function(sh) {
        return { name: sh.name.trim() || xlKind(sh.kind).title, kind: sh.kind, columns: xlChosen(sh) };
    });
    // The default workbook is stored as [] so it follows future defaults.
    var isDefault = sheets.length === 1 && sheets[0].kind === 'journal' &&
                    sheets[0].name === 'Journal' && !sheets[0].columns.length;
    currentSettings.excel_sheets = isDefault ? [] : sheets;
    closeExcelSheets();
    await persistSettings();
});
// Escape cancels this window only (the project window stays open behind it).
document.addEventListener('keydown', function(e) {
    if (e.key !== 'Escape' || document.getElementById('excel-overlay').classList.contains('hidden')) return;
    e.stopImmediatePropagation();
    closeExcelSheets();
}, true);

// ── Settings → Email ──────────────────────────────────────────────────────────
// Server fields are global; "when a copy ends" fields are project-scoped (see
// project.rs). The password goes to the system keyring on Save, never to
// settings.json; the test email uses the typed one without saving it.
var EMAIL_TOGGLES = { 'em-att-checksum': 'email_attach_checksum',
    'em-att-pdf': 'email_attach_pdf', 'em-att-csv': 'email_attach_csv', 'em-att-html': 'email_attach_html' };
var EMAIL_TEXTS = { 'em-to': 'email_to', 'em-host': 'smtp_host', 'em-user': 'smtp_user', 'em-from': 'email_from' };
var EMAIL_PORTS = { starttls: 587, tls: 465, none: 25 };

function populateEmailFields() {
    var s = currentSettings;
    Object.keys(EMAIL_TOGGLES).forEach(function(id) { document.getElementById(id).checked = !!s[EMAIL_TOGGLES[id]]; });
    Object.keys(EMAIL_TEXTS).forEach(function(id) { document.getElementById(id).value = s[EMAIL_TEXTS[id]] || ''; });
    document.getElementById('em-security').value = s.smtp_security || 'starttls';
    document.getElementById('em-port').value = s.smtp_port || 587;
    document.getElementById('em-max-mb').value = s.email_max_mb || 20;
    document.getElementById('em-pass').value = '';
    document.getElementById('em-test-status').textContent = '';
    document.getElementById('em-test-status').className = '';
    refreshPasswordHint();
    refreshOutbox(false);
}

function readEmailFields() {
    var out = {};
    Object.keys(EMAIL_TOGGLES).forEach(function(id) { out[EMAIL_TOGGLES[id]] = document.getElementById(id).checked; });
    Object.keys(EMAIL_TEXTS).forEach(function(id) { out[EMAIL_TEXTS[id]] = document.getElementById(id).value.trim(); });
    out.smtp_security = document.getElementById('em-security').value;
    out.smtp_port = Math.min(65535, Math.max(1, parseInt(document.getElementById('em-port').value, 10) || 587));
    out.email_max_mb = Math.min(100, Math.max(1, parseInt(document.getElementById('em-max-mb').value, 10) || 20));
    out.password = document.getElementById('em-pass').value;   // not a setting: dirty check only
    return out;
}

function emailDraft(f) {
    // A struct argument: serde reads its fields as named in Rust (snake_case).
    return { smtp_host: f.smtp_host, smtp_port: f.smtp_port, smtp_security: f.smtp_security,
             smtp_user: f.smtp_user, email_from: f.email_from, email_to: f.email_to };
}

function refreshPasswordHint() {
    var f = readEmailFields(), el = document.getElementById('em-pass');
    if (!f.smtp_host || !f.smtp_user) { el.placeholder = ''; return; }
    invoke('has_smtp_password', { draft: emailDraft(f) }).then(function(has) {
        el.placeholder = has ? '•••••••• (saved — type to change)' : 'Not saved';
    }).catch(function() { el.placeholder = 'System keyring unavailable'; });
}

function refreshOutbox(send) {
    var st = document.getElementById('em-outbox-status'), btn = document.getElementById('em-outbox-send');
    return invoke('email_outbox', { send: !!send }).then(function(r) {
        st.className = r.error ? 'err' : '';
        st.textContent = r.waiting
            ? r.waiting + ' email(s) waiting' + (r.error ? ' — ' + r.error : '.')
            : (r.sent ? r.sent + ' email(s) sent. No email waiting.' : 'No email waiting.');
        btn.classList.toggle('hidden', !r.waiting);
        return r;
    }).catch(function(e) { st.className = 'err'; st.textContent = String(e); });
}

// Saves the email settings into currentSettings (on Settings → Save), and the
// password into the keyring when one was typed.
async function saveEmailFields() {
    var f = readEmailFields(), pw = f.password;
    delete f.password;
    Object.assign(currentSettings, f);
    if (pw) {
        try { await invoke('set_smtp_password', { draft: emailDraft(f), password: pw }); }
        catch (e) { await showChoice('Password not saved', String(e), [{ label: 'OK', value: 'ok', kind: 'suggested' }]); }
    }
}

// Paper planes: one on each job card (an email when that job ends) and one
// beside Copy (a single email when the whole queue is done). The queue's
// plane greys the job planes, which keep their state for when it is off.
// Nothing is checked = no email. Not saved: chosen for each run.
var queueEmail = false;
var queueEmailBtn = document.getElementById('queue-email-btn');

function emailReady() {
    var s = currentSettings || {};
    return !!((s.email_to || '').trim() && (s.smtp_host || '').trim());
}

function refreshEmailButtons() {
    queueEmailBtn.classList.toggle('on', queueEmail);
    queueEmailBtn.disabled = copyInProgress;
    queueEmailBtn.title = queueEmail ? 'A single email is sent when the whole queue is done — click to cancel'
                                     : 'Email when the whole queue is done';
    jobsContainer.querySelectorAll('.job-group').forEach(function(card) {
        var b = card.querySelector('.job-email-btn');
        if (!b) return;
        var on = card.dataset.email === '1';
        b.classList.toggle('on', on && !queueEmail);
        b.classList.toggle('muted', queueEmail);
        b.disabled = queueEmail || copyInProgress;
        b.title = queueEmail ? 'The queue sends a single email (paper plane beside Copy)'
                : on ? 'An email is sent when this job ends — click to cancel'
                     : 'Email when this job ends';
    });
}

// A plane needs recipients and a server: offer to set them up.
async function emailToggleAllowed() {
    if (emailReady()) return true;
    var go = await showChoice('Email is not set up',
        'Add recipients and an SMTP server in Settings → Email first.', [
            { label: 'Cancel', value: null },
            { label: 'Open Settings', value: 'open', kind: 'suggested' },
        ]);
    if (go === 'open') {
        menuBtn.click();
        document.querySelector('.settings-tab-btn[data-tab="email"]').click();
    }
    return false;
}

queueEmailBtn.addEventListener('click', async function() {
    if (copyInProgress) return;
    if (!queueEmail && !(await emailToggleAllowed())) return;
    queueEmail = !queueEmail;
    refreshEmailButtons();
});

// What the engine does with a job's email: kept for the queue's single
// email, the job's own, or none.
function jobEmailMode(job) {
    if (queueEmail) return 'batch';
    return job.emailMarked ? 'send' : '';
}

document.getElementById('em-security').addEventListener('change', function() {
    // Follow the usual port unless a custom one was set.
    var port = document.getElementById('em-port');
    var usual = Object.keys(EMAIL_PORTS).map(function(k) { return String(EMAIL_PORTS[k]); });
    if (!port.value || usual.indexOf(port.value) >= 0) port.value = EMAIL_PORTS[this.value];
});
['em-host', 'em-user'].forEach(function(id) {
    document.getElementById(id).addEventListener('change', refreshPasswordHint);
});
document.getElementById('em-test').addEventListener('click', async function() {
    var btn = this, st = document.getElementById('em-test-status'), f = readEmailFields();
    btn.disabled = true;
    st.className = '';
    st.textContent = 'Sending…';
    try {
        await invoke('send_test_email', { draft: emailDraft(f), password: f.password });
        st.className = 'ok';
        st.textContent = 'Sent to ' + f.email_to + '.';
    } catch (e) {
        st.className = 'err';
        st.textContent = String(e);
    }
    btn.disabled = false;
});
document.getElementById('em-outbox-send').addEventListener('click', function() {
    var btn = this;
    btn.disabled = true;
    document.getElementById('em-outbox-status').textContent = 'Sending…';
    refreshOutbox(true).then(function() { btn.disabled = false; });
});

// At startup, send what waits in the outbox (after the project is reopened,
// like the update check).
setTimeout(function() {
    invoke('email_outbox', { send: true }).then(function(r) {
        if (r.sent) appendLog('✉  ' + r.sent + ' email(s) sent from the outbox\n');
        if (r.waiting) appendLog('△  ' + r.waiting + ' email(s) still in the outbox' + (r.error ? ' (' + r.error + ')' : '') + '\n');
    }).catch(function() {});
}, 6000);

listen('email-log', function(event) {
    appendLog(event.payload.line);
    logView.scrollTop = logView.scrollHeight;
});
listen('email-outbox', function(event) {
    if (!settingsOverlay.classList.contains('hidden')) refreshOutbox(false);
});

// ── DaVinci Resolve ───────────────────────────────────────────────────────────
// The Resolve button of a job opens this window: one of the folders the job
// copied (Media) goes into a bin of a Resolve project, optionally into a new
// or existing timeline, and optionally gets proxy renders queued (the DIT
// starts them in Resolve).
// Everything goes through resolve_call (resolve.rs → resolve_bridge.py).
// The choices are kept per project (resolve_* settings).
var rvCard = null;
var rvInfo = null;        // project_info of the chosen Resolve project
var rvCurrent = '';       // Resolve's current project name
var rvBusy = false;

function rvCall(cmd, args) { return invoke('resolve_call', { cmd: cmd, args: args || {} }); }
function rvErr(e) { return (e && e.message) ? e.message : String(e); }
function rvEl(id) { return document.getElementById(id); }

function rvStatus(text, kind, retry) {
    var box = rvEl('rv-status');
    box.className = 'rv-status' + (kind ? ' ' + kind : '');
    rvEl('rv-status-text').textContent = text;
    rvEl('rv-retry').classList.toggle('hidden', !retry);
}

function rvFormEnabled(on) {
    rvEl('rv-form').classList.toggle('disabled', !on);
    rvEl('rv-send').disabled = !on || rvBusy;
}

function rvJob(card) {
    var cards = Array.prototype.slice.call(jobsContainer.querySelectorAll('.job-group'));
    return getJobs()[cards.indexOf(card)] || {};
}

function rvSrcBase(job) {
    return (job.src || '').replace(/\\/g, '/').replace(/\/+$/, '').split('/').pop() || '';
}

// The folders the job copied to: recorded when it ran, else worked out from
// its destinations and folder template.
function rvMediaFolders(card) {
    try { var rec = JSON.parse(card.dataset.copied || 'null'); if (rec && rec.length) return rec; } catch(e) {}
    var job = rvJob(card), base = rvSrcBase(job);
    var res = resolveTemplate(job);
    return (job.dsts || []).map(function(d) {
        var p = res && res.path ? joinPath(d, res.path) : d;
        return job.copyAsSubfolder && base ? joinPath(p, base) : p;
    });
}

// "%day/%job" → "J03/A001": each segment resolved like a file name.
function rvBinPath(template, card) {
    var job = rvJob(card), base = rvSrcBase(job);
    var name = job.name || base;
    return (template || '').split('/').map(function(seg) {
        return resolveNameTemplate(seg.replace(/%job\b/g, name), base);
    }).filter(function(s) { return s; }).join('/');
}

function rvOptions(sel, items, value) {
    sel.innerHTML = '';
    items.forEach(function(it) {
        var o = document.createElement('option');
        o.value = it.value; o.textContent = it.label;
        if (it.disabled) o.disabled = true;
        sel.appendChild(o);
    });
    if (value != null && items.some(function(it) { return it.value === value && !it.disabled; })) sel.value = value;
}

function rvFillCodecs(codec) {
    var fmt = (rvInfo.formats || []).find(function(f) { return f.ext === rvEl('rv-format').value; });
    rvOptions(rvEl('rv-codec'), (fmt ? fmt.codecs : []).map(function(c) { return { value: c.name, label: c.label }; }), codec);
}

function rvRefreshBinHint() {
    var path = rvBinPath(rvEl('rv-bin').value, rvCard);
    var exists = rvInfo && (rvInfo.bins || []).indexOf(path) >= 0;
    rvEl('rv-bin-hint').textContent = path ? ('→ ' + path + (exists ? ' (existing bin)' : ' (new bin)')) : 'Bin name, / for sub-bins: %day, %job, %source, %date, %project.';
    var tlName = rvEl('rv-tl-name');
    if (!tlName.dataset.edited) tlName.value = path.split('/').pop() || '';
}

function rvRefreshTimeline() {
    var mode = rvEl('rv-timeline').value;
    // A new timeline: chosen, or made for the proxies when none is.
    var makes = mode === 'new' || (mode === 'none' && rvEl('rv-proxy').checked);
    rvEl('rv-tl-name-row').classList.toggle('hidden', !makes);
    rvEl('rv-fmt-rows').classList.toggle('hidden', !makes);
    rvEl('rv-proxy-opts').classList.toggle('hidden', !rvEl('rv-proxy').checked);
    var presets = rvEl('rv-burn-preset').options.length;
    rvEl('rv-burn').disabled = !presets;
    rvEl('rv-burn-row').classList.toggle('hidden', !rvEl('rv-burn').checked || !presets);
}

// Where the proxies go: the destination root + subfolders, or "Proxy"
// inside the media folder when no destination is chosen.
function sendProxyFolder(dest, subTemplate, card) {
    dest = (dest || '').trim();
    if (!dest) return 'Proxy';
    var sub = rvBinPath(subTemplate, card);
    return sub ? joinPath(dest, sub) : dest;
}
function rvProxyFolder() { return sendProxyFolder(rvEl('rv-dest').value, rvEl('rv-sub').value, rvCard); }

// Resolve renders only into its Media Storage locations (it refuses the
// job without a word otherwise): say so while the form is filled in.
function rvOutsideStorage(folder) {
    var vols = (rvInfo && rvInfo.volumes) || [];
    if (!vols.length || !folder) return false;
    var norm = function(p) { return p.replace(/\\/g, '/').replace(/\/+$/, ''); };
    var f = norm(folder);
    return !vols.some(function(v) { v = norm(v); return f === v || f.indexOf(v + '/') === 0; });
}

function rvRefreshDest() {
    var dest = rvEl('rv-dest').value.trim();
    rvEl('rv-sub').disabled = !dest;
    var folder = dest ? rvProxyFolder() : joinPath(sendMediaPath() || '', 'Proxy');
    var hint = dest
        ? '→ ' + rvProxyFolder()
        : '→ ' + joinPath(sendMediaPath() || '…', 'Proxy') + ' (choose a destination to write them on an editing drive)';
    var outside = rvEl('rv-proxy').checked && rvOutsideStorage(dest || sendMediaPath() ? folder : '');
    if (outside) hint += '\n⚠ Not in Resolve\'s Media Storage: add this folder (or one above it) in Resolve → Preferences → System → Media Storage, or Resolve will not queue the proxies.';
    var el = rvEl('rv-dest-hint');
    el.textContent = hint;
    el.classList.toggle('warn', outside);
}

// Usual sizes and frame rates of a new timeline.
var FMT_SIZES = [
    { value: 'hd',  label: 'HD — 1920 × 1080',     w: 1920, h: 1080 },
    { value: 'uhd', label: 'UHD — 3840 × 2160',    w: 3840, h: 2160 },
    { value: '2k',  label: 'DCI 2K — 2048 × 1080', w: 2048, h: 1080 },
    { value: '4k',  label: 'DCI 4K — 4096 × 2160', w: 4096, h: 2160 },
];
var FMT_RATES = ['23.976', '24', '25', '29.97', '30', '48', '50', '59.94', '60'];

function fmtFps(v) {
    var f = parseFloat(v);
    if (!isFinite(f) || f <= 0) return '';
    return f === Math.round(f) ? String(f) : String(+f.toFixed(3));
}

// ── Resolve: settings of a new timeline ─────────────────────────────────────
// "Use project settings" (the timeline follows the project, as Resolve does by
// default) or custom settings for this timeline only, in two tabs like
// Resolve's own: Format and Color. Starting values: the project's. Resolve
// cannot list the valid values of a setting: timeline_options tries
// candidates and keeps those it takes (once per project).
var rvTl = { mode: 'project', values: {}, tab: 'format' };
var rvTlOptions = null;   // { project, lists… } from timeline_options

var RV_SCALING = [
    { value: 'scaleToFit',  label: 'Scale entire image to fit' },
    { value: 'scaleToCrop', label: 'Scale full frame with crop' },
    { value: 'centerCrop',  label: 'Center crop with no resizing' },
    { value: 'stretch',     label: 'Stretch frame to all corners' },
];
var RV_SCIENCE = [
    { value: 'davinciYRGB', label: 'DaVinci YRGB' },
    { value: 'davinciYRGBColorManagedv2', label: 'DaVinci YRGB Color Managed' },
    { value: 'acescct', label: 'ACEScct' },
    { value: 'acescc', label: 'ACEScc' },
];
var RV_LABELS = {
    square: 'Square', '16_9': '16:9 anamorphic', '4_3': '4:3 standard definition', cinemascope: 'Cinemascope',
    aces_1_1: 'ACES 1.1', 'aces_1.1': 'ACES 1.1', 'aces_1.3': 'ACES 1.3', 'aces_2.0': 'ACES 2.0',
};

function rvList(values, current) {
    var list = (values || []).slice();
    if (current && list.indexOf(current) < 0) list.unshift(current);
    return list.map(function(v) { return { value: v, label: RV_LABELS[v] || v }; });
}

function rvTlNorm(v) {
    v = Object.assign({}, v);
    var fr = String(v.timelineFrameRate || '');
    if (fr) v.timelineFrameRate = fmtFps(fr.replace(' DF', '')) + (fr.indexOf(' DF') >= 0 ? ' DF' : '');
    return v;
}

// The fields shown for these values (the colour ones depend on the mode).
function rvTlFields(v) {
    var o = rvTlOptions || {};
    var f = [
        { tab: 'format', key: '_size', label: 'Resolution', type: 'size' },
        { tab: 'format', key: 'timelineResolutionWidth', key2: 'timelineResolutionHeight', label: 'Width × height', type: 'pair' },
        { tab: 'format', key: 'timelinePixelAspectRatio', label: 'Pixel aspect ratio', list: o.timelinePixelAspectRatio },
        { tab: 'format', key: 'timelineFrameRate', label: 'Frame rate', list: o.timelineFrameRate || FMT_RATES },
        { tab: 'format', key: 'timelineInterlaceProcessing', label: 'Enable interlace processing', type: 'check' },
        { tab: 'format', key: 'timelineInputResMismatchBehavior', label: 'Mismatched resolution', items: RV_SCALING },
        { tab: 'format', key: 'timelineOutputResMatchTimelineRes', label: 'Output resolution matches the timeline', type: 'check' },
    ];
    if (v.timelineOutputResMatchTimelineRes !== '1') {
        f.push({ tab: 'format', key: 'timelineOutputResolutionWidth', key2: 'timelineOutputResolutionHeight', label: 'Output width × height', type: 'pair' },
               { tab: 'format', key: 'timelineOutputPixelAspectRatio', label: 'Output pixel aspect ratio', list: o.timelinePixelAspectRatio },
               { tab: 'format', key: 'timelineOutputResMismatchBehavior', label: 'Output scaling', items: RV_SCALING });
    }
    var sci = v.colorScienceMode;
    f.push({ tab: 'color', key: 'colorScienceMode', label: 'Color science', items: RV_SCIENCE });
    if (sci === 'davinciYRGBColorManagedv2') {
        f.push({ tab: 'color', key: 'isAutoColorManage', label: 'Automatic color management', type: 'check' });
        if (v.isAutoColorManage === '1') {
            f.push({ tab: 'color', key: 'rcmPresetMode', label: 'Color processing mode', list: o.rcmPresetMode });
        } else {
            f.push({ tab: 'color', key: 'separateColorSpaceAndGamma', label: 'Separate color space and gamma', type: 'check' });
            if (v.separateColorSpaceAndGamma === '1') {
                f.push({ tab: 'color', key: 'colorSpaceTimeline', key2: 'colorSpaceTimelineGamma', label: 'Timeline color space', type: 'pairsel', list: o.gamuts, list2: o.gammas },
                       { tab: 'color', key: 'colorSpaceOutput', key2: 'colorSpaceOutputGamma', label: 'Output color space', type: 'pairsel', list: o.gamuts, list2: o.gammas });
            } else {
                f.push({ tab: 'color', key: 'colorSpaceTimeline', label: 'Timeline color space', list: o.spaces },
                       { tab: 'color', key: 'colorSpaceOutput', label: 'Output color space', list: o.spaces });
            }
            f.push({ tab: 'color', key: 'timelineWorkingLuminanceMode', label: 'Timeline working luminance', list: o.timelineWorkingLuminanceMode },
                   { tab: 'color', key: 'colorSpaceOutputGamutLimit', label: 'Limit output gamut to', list: o.gamut_limits },
                   { tab: 'color', key: 'inputDRT', label: 'Input DRT tone mapping', list: o.inputDRT },
                   { tab: 'color', key: 'outputDRT', label: 'Output DRT tone mapping', list: o.outputDRT },
                   { tab: 'color', key: 'useInverseDRT', label: 'Use inverse DRT for SDR to HDR conversion', type: 'check' },
                   { tab: 'color', key: 'useCATransform', label: 'Use white point adaptation', type: 'check' },
                   { tab: 'color', key: 'useColorSpaceAwareGradingTools', label: 'Use color space aware grading tools', type: 'check' });
        }
    } else if (sci === 'acescct' || sci === 'acescc') {
        f.push({ tab: 'color', key: 'acesVersion', label: 'ACES version', list: o.acesVersion },
               { tab: 'color', key: 'colorAcesODT', label: 'ACES output transform', list: o.aces_odts });
    }
    f.push({ tab: 'color', key: 'imageResizingGamma', label: 'Image resizing gamma', list: o.imageResizingGamma },
           { tab: 'color', key: 'graphicsWhiteLevel', label: 'Graphics white level', list: o.graphicsWhiteLevel });
    return f;
}

function rvTlSelect(items, value, onChange) {
    var sel = document.createElement('select');
    sel.className = 'modal-input job-hash-select';
    rvOptions(sel, items, value);
    sel.addEventListener('change', function() { onChange(sel.value); });
    return sel;
}

function rvTlRender() {
    var v = rvTl.values;
    var bodies = { format: rvEl('rv-tab-format'), color: rvEl('rv-tab-color') };
    bodies.format.innerHTML = ''; bodies.color.innerHTML = '';
    function set(k, val, rerender) { v[k] = val; if (rerender) rvTlRender(); }
    rvTlFields(v).forEach(function(fd) {
        var row;
        if (fd.type === 'check') {
            row = document.createElement('label');
            row.className = 'toggle-label';
            row.innerHTML = '<input type="checkbox"><span class="toggle-track"><span class="toggle-thumb"></span></span><span></span>';
            row.lastChild.textContent = fd.label;
            var cb = row.firstChild;
            cb.checked = v[fd.key] === '1';
            cb.addEventListener('change', function() { set(fd.key, cb.checked ? '1' : '0', true); });
        } else {
            row = document.createElement('div');
            row.className = 'struct-field';
            var lab = document.createElement('span');
            lab.className = 'struct-field-label';
            lab.textContent = fd.label;
            row.appendChild(lab);
            if (fd.type === 'size') {
                var w = +v.timelineResolutionWidth, h = +v.timelineResolutionHeight;
                var preset = FMT_SIZES.find(function(p) { return p.w === w && p.h === h; });
                row.appendChild(rvTlSelect(FMT_SIZES.concat([{ value: 'custom', label: 'Custom' }]), preset ? preset.value : 'custom', function(val) {
                    var p = FMT_SIZES.find(function(x) { return x.value === val; });
                    if (p) { v.timelineResolutionWidth = String(p.w); v.timelineResolutionHeight = String(p.h); }
                    rvTlRender();
                }));
            } else if (fd.type === 'pair') {
                var pair = document.createElement('span');
                pair.className = 'rv-pair';
                [fd.key, fd.key2].forEach(function(k) {
                    var inp = document.createElement('input');
                    inp.className = 'modal-input'; inp.type = 'number'; inp.min = '32'; inp.step = '2';
                    inp.value = v[k] || '';
                    inp.addEventListener('change', function() { set(k, String(parseInt(inp.value, 10) || ''), /^timelineResolution/.test(k)); });
                    pair.appendChild(inp);
                });
                row.appendChild(pair);
            } else if (fd.type === 'pairsel') {
                var ps = document.createElement('span');
                ps.className = 'rv-pair';
                ps.appendChild(rvTlSelect(rvList(fd.list, v[fd.key]), v[fd.key], function(val) { set(fd.key, val); }));
                ps.appendChild(rvTlSelect(rvList(fd.list2, v[fd.key2]), v[fd.key2], function(val) { set(fd.key2, val); }));
                row.appendChild(ps);
            } else {
                var items = fd.items || rvList(fd.list, v[fd.key]);
                if (v[fd.key] && !items.some(function(it) { return it.value === v[fd.key]; }))
                    items = [{ value: v[fd.key], label: RV_LABELS[v[fd.key]] || v[fd.key] }].concat(items);
                row.appendChild(rvTlSelect(items, v[fd.key], function(val) { set(fd.key, val, /^(colorScienceMode)$/.test(fd.key)); }));
            }
        }
        bodies[fd.tab].appendChild(row);
    });
    rvEl('rv-tab-format').classList.toggle('hidden', rvTl.tab !== 'format');
    rvEl('rv-tab-color').classList.toggle('hidden', rvTl.tab !== 'color');
    document.querySelectorAll('#rv-tl-panel .rv-tab').forEach(function(b) { b.classList.toggle('active', b.dataset.tab === rvTl.tab); });
}

function rvTlProjectText() {
    var p = (rvInfo && rvInfo.timeline_settings) || {};
    if (!p.timelineResolutionWidth) return '';
    var sci = RV_SCIENCE.find(function(x) { return x.value === p.colorScienceMode; });
    return p.timelineResolutionWidth + ' × ' + p.timelineResolutionHeight + ' · ' + fmtFps(p.timelineFrameRate) + ' fps' +
        (sci ? ' · ' + sci.label : '');
}

function rvTlRefresh() {
    var custom = rvTl.mode === 'custom';
    rvEl('rv-tl-mode').value = rvTl.mode;
    rvEl('rv-tl-panel').classList.toggle('hidden', !custom);
    var proj = rvTlProjectText();
    rvEl('rv-tl-hint').textContent = custom
        ? 'For this timeline only: “Use project settings” is unchecked in its Timeline Settings.' +
          (rvTlOptions && !rvTlOptions.checked ? ' The lists could not be checked against Resolve.' : '')
        : 'The timeline keeps “Use project settings”' + (proj ? ': ' + proj : '') + '.';
    if (custom) rvTlRender();
}

// Starts the block from the job's plan, else from the project.
function rvTlStart(s) {
    rvTl.mode = s.resolve_tl_mode === 'custom' ? 'custom' : 'project';
    var proj = (rvInfo && rvInfo.timeline_settings) || {};
    rvTl.values = rvTlNorm(Object.assign({}, proj, s.resolve_tl_mode === 'custom' ? (s.resolve_tl_values || {}) : {}));
    rvTl.tab = 'format';
    if (rvTl.mode === 'custom') rvTlLoadOptions(); else rvTlRefresh();
}

async function rvTlLoadOptions() {
    if (rvTlOptions && rvInfo && rvTlOptions.project === rvInfo.project) { rvTlRefresh(); return; }
    if (!rvInfo) { rvTlRefresh(); return; }
    rvTlRefresh();
    rvEl('rv-tl-hint').textContent = 'Reading the values Resolve accepts…';
    try {
        rvTlOptions = await rvCall('timeline_options', { project: rvEl('rv-project').value });
        rvTlOptions.project = rvInfo.project;
    } catch (e) {
        rvTlOptions = null;
        rvStatus(rvErr(e), 'err', true);
    }
    rvTlRefresh();
}

// The values sent: those of the fields shown (the others do not apply).
function rvTlChosen() {
    if (rvTl.mode !== 'custom') return {};
    var out = {};
    rvTlFields(rvTl.values).forEach(function(fd) {
        [fd.key, fd.key2].forEach(function(k) { if (k && k[0] !== '_' && rvTl.values[k] != null) out[k] = String(rvTl.values[k]); });
    });
    return out;
}

rvEl('rv-tl-mode').addEventListener('change', function() {
    rvTl.mode = this.value;
    if (rvTl.mode === 'custom') rvTlLoadOptions(); else rvTlRefresh();
});
document.querySelectorAll('#rv-tl-panel .rv-tab').forEach(function(b) {
    b.addEventListener('click', function() { rvTl.tab = b.dataset.tab; rvTlRender(); });
});

// The target picks a format and codec from Resolve's own lists.
var RV_TARGETS = {
    edit: { format: /quicktime/i, codecs: [/prores 422 proxy/i, /prores.*lt/i, /prores/i], ale: false },
    avid: { format: /op-?atom/i,  codecs: [/dnxhr lb/i, /dnxhd.*36/i, /dnx/i],              ale: true },
};
function rvApplyTarget() {
    var t = RV_TARGETS[rvEl('rv-target').value];
    if (!t || !rvInfo) return;
    var fmts = rvInfo.formats || [];
    var fmt = fmts.find(function(f) { return t.format.test(f.name); }) ||
              (rvEl('rv-target').value === 'avid' ? fmts.find(function(f) { return /mxf/i.test(f.name); }) : null);
    if (!fmt) return;
    rvEl('rv-format').value = fmt.ext;
    var codec = null;
    t.codecs.some(function(re) { codec = fmt.codecs.find(function(c) { return re.test(c.label); }); return !!codec; });
    rvFillCodecs(codec ? codec.name : null);
    rvEl('rv-ale').checked = t.ale;
}

async function rvLoadProject(path) {
    rvInfo = null;
    rvFormEnabled(false);
    var name = path.split('/').pop();
    rvStatus(name === rvCurrent ? 'Reading ' + name + '…' : 'Opening ' + name + ' in Resolve…');
    try {
        rvInfo = await rvCall('project_info', { project: path });
    } catch (e) {
        rvStatus(rvErr(e), 'err', true);
        return;
    }
    rvCurrent = rvInfo.project;
    var st = rvInfo.settings || {};
    rvEl('rv-project-hint').textContent = 'Project settings: ' + st.width + '×' + st.height + ' · ' + st.fps + ' fps · ' + st.colour +
        '. A new timeline uses them.';
    var bins = rvEl('rv-bins'); bins.innerHTML = '';
    (rvInfo.bins || []).forEach(function(b) { var o = document.createElement('option'); o.value = b; bins.appendChild(o); });
    var s = sendDefaults();
    var tls = [{ value: 'none', label: 'No timeline' }, { value: 'new', label: 'New timeline' }]
        .concat((rvInfo.timelines || []).map(function(t) { return { value: 'tl:' + t, label: 'Add to “' + t + '”' }; }));
    rvOptions(rvEl('rv-timeline'), tls, s.resolve_timeline || 'new');
    rvOptions(rvEl('rv-format'), (rvInfo.formats || []).map(function(f) { return { value: f.ext, label: f.name }; }), s.resolve_proxy_ext || 'mov');
    rvFillCodecs(s.resolve_proxy_codec || 'ProRes422Proxy');
    rvEl('rv-target').value = s.resolve_proxy_target || 'edit';
    if (rvEl('rv-target').value !== 'custom' && !s.resolve_proxy_codec) rvApplyTarget();
    rvEl('rv-ale').checked = !!s.resolve_proxy_ale;
    var burns = rvInfo.burn_ins || [];
    rvOptions(rvEl('rv-burn-preset'), burns.map(function(b) { return { value: b, label: b }; }), s.resolve_proxy_burn_in);
    rvEl('rv-burn').checked = !!s.resolve_proxy_burn_in && burns.indexOf(s.resolve_proxy_burn_in) >= 0;
    rvTlStart(s);
    rvRefreshBinHint();
    rvRefreshTimeline();
    rvRefreshDest();
    rvStatus(rvEl('rv-status-text').dataset.product + ' — project: ' + rvInfo.project + sendModeNote(), 'ok');
    rvFormEnabled(true);
}

async function rvConnect() {
    rvFormEnabled(false);
    rvStatus('Connecting to DaVinci Resolve…');
    var status, list;
    try {
        status = await rvCall('status');
        list = await rvCall('projects');
    } catch (e) {
        rvStatus(rvErr(e), 'err', true);
        return;
    }
    if (!status.studio) {
        rvStatus('External scripting needs DaVinci Resolve Studio.', 'err', true);
        return;
    }
    rvEl('rv-status-text').dataset.product = status.product + ' ' + status.version;
    rvCurrent = list.current;
    var projects = list.projects || [];
    var saved = sendDefaults().resolve_project;
    var current = projects.find(function(p) { return p.split('/').pop() === list.current; });
    rvOptions(rvEl('rv-project'), projects.map(function(p) {
        return { value: p, label: p + (p === current ? '  (open in Resolve)' : '') };
    }), projects.indexOf(saved) >= 0 ? saved : current);
    if (!rvEl('rv-project').value) { rvStatus('No project in this Resolve database.', 'err', true); return; }
    await rvLoadProject(rvEl('rv-project').value);
}

// The job's "send to" window.
// Before the job has copied, the window plans the send: it is stored on the
// card (card.dataset.send) and runs by itself when the job's copy ends
// (launchCopy → queuePlannedSend). Once the job is done, it sends at once.
var sendFolders = [];     // the job's media folders (one per destination)

function sendPlan(card) {
    try { return card && card.dataset.send ? JSON.parse(card.dataset.send) : null; } catch(e) { return null; }
}

// The form's starting values: the job's planned send, else the last choices.
function sendDefaults() {
    var plan = sendPlan(rvCard);
    return Object.assign({}, currentSettings || {}, plan ? plan.settings : {});
}

// Send now (the job is done) or plan the send for the end of its copy.
function sendNowMode() { return !!rvCard && rvCard.dataset.status === 'done'; }

function sendModeNote() {
    return sendNowMode() ? '' : ' · sent when the job’s copy ends';
}

function sendMediaPath() { return sendFolders[+rvEl('rv-media').value] || ''; }

function sendRefreshButtons() {
    var plan = sendPlan(rvCard);
    rvEl('rv-send').textContent = sendNowMode() ? 'Send now' : (plan ? 'Update plan' : 'Send after the copy');
    rvEl('rv-unplan').classList.toggle('hidden', !plan);
}

function refreshSendButton(card) {
    var b = card && card.querySelector('.job-resolve-btn');
    if (!b) return;
    var plan = sendPlan(card);
    b.classList.toggle('on', !!plan);
    b.title = plan ? 'Sent to DaVinci Resolve when this job ends — click to change'
                   : 'Send to DaVinci Resolve: bin, timeline, proxies';
}

async function openSendWindow(card) {
    rvCard = card;
    var plan = sendPlan(card);
    sendFolders = rvMediaFolders(card);
    var now = sendNowMode();
    var exist = [];
    if (now) { try { exist = await invoke('paths_exist', { paths: sendFolders }); } catch(e) {} }
    rvOptions(rvEl('rv-media'), sendFolders.map(function(f, i) {
        return { value: String(i), label: f + (now && !exist[i] ? '  (missing)' : ''), disabled: now && !exist[i] };
    }), plan ? String(plan.media) : null);
    if (rvEl('rv-media').selectedOptions.length && rvEl('rv-media').selectedOptions[0].disabled) rvEl('rv-media').value = '';
    if (!rvEl('rv-media').value) {
        var first = rvEl('rv-media').querySelector('option:not([disabled])');
        if (first) rvEl('rv-media').value = first.value;
    }
    sendRefreshButtons();
    rvEl('resolve-overlay').classList.remove('hidden');
    openResolveForm();
    sendRefreshPreview();
}

// What the send takes (the card's camera files) and leaves out, with why:
// the copied folder once the job is done, else the job's source.
var sendPreviewSeq = 0;
async function sendRefreshPreview() {
    var box = rvEl('send-preview');
    var seq = ++sendPreviewSeq;
    var done = sendNowMode();
    var folder = done ? sendMediaPath() : (rvJob(rvCard).src || '');
    if (!folder) { box.classList.add('hidden'); return; }
    var proxy = rvProxyFolder();
    var res = null;
    try { res = await invoke('media_preview', { media: folder, proxyFolder: proxy }); } catch (e) {}
    if (seq !== sendPreviewSeq) return;
    box.innerHTML = '';
    if (!res) { box.classList.add('hidden'); return; }
    box.classList.remove('hidden');
    function details(summary, why, items) {
        var d = document.createElement('details');
        var sm = document.createElement('summary');
        sm.textContent = summary;
        if (why) { var w = document.createElement('span'); w.className = 'why'; w.textContent = ' — ' + why; sm.appendChild(w); }
        d.appendChild(sm);
        var ul = document.createElement('ul');
        items.slice(0, 300).forEach(function(t) { var li = document.createElement('li'); li.textContent = t; li.title = t; ul.appendChild(li); });
        if (items.length > 300) { var li = document.createElement('li'); li.textContent = '… ' + (items.length - 300) + ' more'; ul.appendChild(li); }
        d.appendChild(ul);
        box.appendChild(d);
    }
    var inc = res.included || [];
    if (!inc.length) {
        var none = document.createElement('div');
        none.textContent = 'No camera clip found in ' + folder + '.';
        box.appendChild(none);
    } else {
        details(inc.length + ' clip(s) imported and put on the timeline' + (res.kind ? ' (.' + res.kind + ')' : ''), done ? '' : 'read on the job\'s source',
                inc.map(function(c) { return (c.rel ? c.rel + '/' : '') + c.name + (c.frames ? '  (' + c.frames + ' frames)' : ''); }));
    }
    (res.excluded || []).forEach(function(e) {
        details(e.files.length + ' file(s) left out', e.why, e.files);
    });
}

// No media folder to send: no destination, or (job done) none left on disk.
function sendNoMedia() {
    if (rvEl('rv-media').value) return false;
    rvStatus(sendFolders.length ? 'The folders this job copied are missing.' : 'Add a destination to this job first.', 'err');
    return true;
}

function openResolveForm() {
    var s = sendDefaults();
    var plan = sendPlan(rvCard);
    rvEl('rv-bin').value = s.resolve_bin || '%day/%job';
    delete rvEl('rv-tl-name').dataset.edited;
    if (plan && plan.tl_name) {
        rvEl('rv-tl-name').value = plan.tl_name;
        rvEl('rv-tl-name').dataset.edited = '1';
    }
    rvEl('rv-proxy').checked = !!s.resolve_proxy;
    rvEl('rv-size').value = s.resolve_proxy_size || 'hd';
    rvEl('rv-dest').value = s.resolve_proxy_dest || '';
    rvEl('rv-sub').value = s.resolve_proxy_sub || '%day/%job';
    rvEl('rv-burn-preset').innerHTML = '';
    rvTl.mode = s.resolve_tl_mode === 'custom' ? 'custom' : 'project';
    rvTlRefresh();
    rvRefreshDest();
    rvEl('rv-project-hint').textContent = '';
    rvRefreshTimeline();
    if (sendNoMedia()) { rvFormEnabled(false); return; }
    rvConnect();
}

// The Resolve form as a plan: settings-shaped (resolve_* keys).
function rvFormPlan() {
    var tlName = rvEl('rv-tl-name');
    var plan = {
        media: +rvEl('rv-media').value,
        tl_name: tlName.dataset.edited ? tlName.value.trim() : '',
        settings: {
            resolve_project: rvEl('rv-project').value, resolve_bin: rvEl('rv-bin').value.trim() || '%day/%job',
            resolve_timeline: rvEl('rv-timeline').value, resolve_proxy: rvEl('rv-proxy').checked,
            resolve_proxy_ext: rvEl('rv-format').value, resolve_proxy_codec: rvEl('rv-codec').value,
            resolve_proxy_size: rvEl('rv-size').value, resolve_proxy_target: rvEl('rv-target').value,
            resolve_proxy_dest: rvEl('rv-dest').value.trim(), resolve_proxy_sub: rvEl('rv-sub').value.trim() || '%day/%job',
            resolve_proxy_burn_in: rvEl('rv-burn').checked ? rvEl('rv-burn-preset').value : '',
            resolve_proxy_ale: rvEl('rv-ale').checked,
        },
    };
    plan.settings.resolve_tl_mode = rvTl.mode;
    plan.settings.resolve_tl_values = rvTlChosen();
    return plan;
}

// The plan's choices become the project's defaults for the next job.
function sendKeepDefaults(plan) {
    var keep = Object.assign({}, plan.settings);
    // Custom timeline settings are for that job only.
    Object.keys(keep).forEach(function(k) { if (/^resolve_tl_/.test(k)) delete keep[k]; });
    if ((keep.resolve_timeline || '').indexOf('tl:') === 0) keep.resolve_timeline = 'new';
    Object.assign(currentSettings, keep);
    persistSettings();
}

// The button of the window: send at once, or store the plan on the job.
async function sendFromWindow(plan) {
    sendKeepDefaults(plan);
    if (sendNowMode()) { await sendRun(rvCard, plan, sendMediaPath()); return; }
    rvCard.dataset.send = JSON.stringify(plan);
    refreshSendButton(rvCard);
    rvEl('resolve-overlay').classList.add('hidden');
}

// Runs one send, from the window or at the end of a job. Sends go one at a
// time (sendChain); the result goes to the log, and to the window when it
// shows that job.
var sendChain = Promise.resolve();
function sendRun(card, plan, media) {
    var run = sendChain.then(function() { return sendRunOne(card, plan, media); });
    sendChain = run.catch(function() {});
    return run;
}

async function sendRunOne(card, plan, media) {
    function shown() {
        return !rvEl('resolve-overlay').classList.contains('hidden') && rvCard === card;
    }
    rvBusy = true;
    rvFormEnabled(false);
    var label = (media || '').split(/[\\/]/).pop();
    if (shown()) rvStatus('Sending ' + label + ' to Resolve…');
    if (!media) {
        appendLog('✖  Resolve — no media folder to send\n');
    } else {
        try {
            var parts = await rvSendNow(plan, card, media);
            if (shown()) rvStatus('Done: ' + parts.text + '.', parts.warn ? 'err' : 'ok');
            appendLog((parts.warn ? '△  ' : '◈  ') + 'Resolve — ' + label + ': ' + parts.text + '\n');
        } catch (e) {
            if (shown()) rvStatus(rvErr(e), 'err', true);
            appendLog('✖  Resolve — ' + label + ': ' + rvErr(e) + '\n');
        }
    }
    rvBusy = false;
    if (!rvEl('resolve-overlay').classList.contains('hidden')) rvFormEnabled(!!rvInfo);
}

// At the end of a job: its planned send, with the folders it copied to.
function queuePlannedSend(card, ok) {
    var plan = sendPlan(card);
    if (!plan) return;
    if (!ok) { appendLog('△  Resolve — not sent: the job did not end cleanly\n'); return; }
    var folders = [];
    try { folders = JSON.parse(card.dataset.copied || '[]'); } catch(e) {}
    sendRun(card, plan, folders[plan.media] || folders[0] || '');
}

async function rvSendNow(plan, card, media) {
    var st = plan.settings;
    var bin = rvBinPath(st.resolve_bin, card);
    var tl = st.resolve_timeline || 'none';
    var existing = tl.indexOf('tl:') === 0;
    var res = await rvCall('send', {
        project: st.resolve_project, media: media, bin: bin,
        timeline_mode: existing ? 'existing' : tl,
        timeline_name: existing ? tl.slice(3) : (plan.tl_name || bin.split('/').pop()),
        timeline_settings: st.resolve_tl_mode === 'custom' ? (st.resolve_tl_values || {}) : null,
        proxy: { enabled: !!st.resolve_proxy, ext: st.resolve_proxy_ext, codec: st.resolve_proxy_codec,
                 size: st.resolve_proxy_size, folder: sendProxyFolder(st.resolve_proxy_dest, st.resolve_proxy_sub, card),
                 ale: !!st.resolve_proxy_ale, burn_in: st.resolve_proxy_burn_in || '' },
    });
    var parts = [res.imported ? res.imported + ' clip(s) imported' : res.reused + ' clip(s) already there',
                 'bin ' + bin];
    if (res.timeline) parts.push('timeline “' + res.timeline + '”');
    var nclips = (res.jobs || []).reduce(function(n, j) { return n + (j.clips || 0); }, 0);
    if (res.jobs && res.jobs.length) parts.push(nclips + ' proxies in the render queue (' + res.jobs.length +
        ' job(s), not started: Deliver page)');
    var warnings = res.warnings || [];
    if (st.resolve_proxy && !(res.jobs && res.jobs.length)) parts.push('no proxy queued');
    if (warnings.length) parts.push(warnings.join('; '));
    // Refresh bins / timelines for a next send.
    if (rvInfo && rvInfo.project === st.resolve_project.split('/').pop()) {
        if ((rvInfo.bins || []).indexOf(bin) < 0) rvInfo.bins = (rvInfo.bins || []).concat([bin]);
        [res.timeline].forEach(function(t) {
            if (t && rvInfo.timelines.indexOf(t) < 0) rvInfo.timelines.push(t);
        });
    }
    return { text: parts.join(' · '), warn: warnings.length > 0 || (st.resolve_proxy && !(res.jobs && res.jobs.length)) };
}

async function rvSend() {
    if (rvBusy || !rvInfo) return;
    var plan = rvFormPlan();
    if (!rvEl('rv-media').value || !rvBinPath(plan.settings.resolve_bin, rvCard)) return;
    if (plan.settings.resolve_proxy && !plan.settings.resolve_proxy_codec) { rvStatus('Choose a proxy codec.', 'err'); return; }
    await sendFromWindow(plan);
}

rvEl('rv-close').addEventListener('click', function() { rvEl('resolve-overlay').classList.add('hidden'); });
rvEl('rv-send').addEventListener('click', rvSend);
rvEl('rv-unplan').addEventListener('click', function() {
    if (!rvCard) return;
    delete rvCard.dataset.send;
    refreshSendButton(rvCard);
    sendRefreshButtons();
    rvStatus('Nothing planned for this job any more.', 'ok');
});
rvEl('rv-retry').addEventListener('click', function() {
    if (rvEl('rv-project').value && rvEl('rv-status-text').dataset.product) rvLoadProject(rvEl('rv-project').value);
    else rvConnect();
});
rvEl('rv-project').addEventListener('change', function() { rvLoadProject(this.value); });
rvEl('rv-bin').addEventListener('input', rvRefreshBinHint);
rvEl('rv-tl-name').addEventListener('input', function() { this.dataset.edited = '1'; });
rvEl('rv-timeline').addEventListener('change', rvRefreshTimeline);
rvEl('rv-proxy').addEventListener('change', function() { rvRefreshTimeline(); rvRefreshDest(); });
rvEl('rv-format').addEventListener('change', function() { rvFillCodecs(null); rvEl('rv-target').value = 'custom'; });
rvEl('rv-codec').addEventListener('change', function() { rvEl('rv-target').value = 'custom'; });
rvEl('rv-target').addEventListener('change', rvApplyTarget);
rvEl('rv-burn').addEventListener('change', rvRefreshTimeline);
rvEl('rv-dest').addEventListener('input', rvRefreshDest);
rvEl('rv-sub').addEventListener('input', rvRefreshDest);
rvEl('rv-media').addEventListener('change', function() { rvRefreshDest(); sendRefreshPreview(); });
rvEl('rv-dest-browse').addEventListener('click', async function() {
    try {
        var dir = await window.__TAURI__.dialog.open({ directory: true, multiple: false,
            defaultPath: rvEl('rv-dest').value.trim() || undefined, title: 'Proxy destination' });
        if (dir) { rvEl('rv-dest').value = dir; rvRefreshDest(); }
    } catch (e) {}
});
document.addEventListener('keydown', function(e) {
    if (e.key !== 'Escape' || rvEl('resolve-overlay').classList.contains('hidden')) return;
    e.stopImmediatePropagation();
    rvEl('resolve-overlay').classList.add('hidden');
}, true);

// ── Generic confirm / choice modal ─────────────────────────────────────────────
// showChoice(title, message, buttons) where buttons = [{label, value, kind}],
// kind ∈ {'suggested','danger', undefined}. Resolves to the chosen value, or null
// if dismissed via Escape. Independent of the copy-prompt overlay so it can be
// shown at any time (including while a copy prompt would be active).
function showChoice(title, message, buttons) {
    return new Promise(function(resolve) {
        var overlay = document.getElementById('confirm-overlay');
        var titleEl = document.getElementById('confirm-title');
        var msgEl   = document.getElementById('confirm-message');
        var row     = document.getElementById('confirm-btn-row');
        titleEl.textContent = title;
        msgEl.textContent   = message;
        row.innerHTML = '';

        function close(value) {
            overlay.classList.add('hidden');
            document.removeEventListener('keydown', onKey);
            resolve(value);
        }
        function onKey(e) { if (e.key === 'Escape') close(null); }

        buttons.forEach(function(b) {
            var btn = document.createElement('button');
            btn.className = 'action-btn' +
                (b.kind === 'suggested' ? ' suggested' : '') +
                (b.kind === 'danger'    ? ' danger'    : '');
            btn.textContent = b.label;
            btn.addEventListener('click', function() { close(b.value); });
            row.appendChild(btn);
        });

        document.addEventListener('keydown', onKey);
        overlay.classList.remove('hidden');
    });
}

// Two-button yes/no helper built on showChoice. Resolves true / false.
function confirmDialog(title, message, confirmLabel, cancelLabel, danger) {
    return showChoice(title, message, [
        { label: cancelLabel,  value: false },
        { label: confirmLabel, value: true, kind: danger ? 'danger' : 'suggested' },
    ]).then(function(v) { return v === true; });
}

// ── Drag & drop ───────────────────────────────────────────────────────────────
(async function setupDragDrop() {
    try {
        // Listen on THIS webview only: a global listen() also receives drops
        // made on the Verifier window.
        await window.__TAURI__.webview.getCurrentWebview().listen('tauri://drag-drop', function(event) {
            var paths = event.payload.paths;
            if (!paths || paths.length === 0) return;
            // Jobs cannot be edited while a copy runs (see setJobsLocked).
            if (copyInProgress) return;

            var droppedPath = paths[0];
            // Tauri labels the drop position "physical", but only WebView2
            // (Windows) really reports physical pixels. On Linux, wry passes
            // the GTK widget coordinates, which are already CSS/logical pixels
            // (dividing them by the scale factor shifted drops into the wrong
            // column on scaled displays). Convert on Windows only.
            var isWindows = /Windows/i.test(navigator.userAgent);
            var dpr   = isWindows ? (window.devicePixelRatio || 1) : 1;
            var dropY = event.payload.position ? event.payload.position.y / dpr : 0;

            var jobCards  = Array.from(jobsContainer.querySelectorAll('.job-group'));
            var targetCard = null;
            for (var j = 0; j < jobCards.length; j++) {
                var r = jobCards[j].getBoundingClientRect();
                if (dropY >= r.top && dropY <= r.bottom + 40) {
                    targetCard = jobCards[j];
                    break;
                }
            }
            if (!targetCard && jobCards.length > 0) targetCard = jobCards[jobCards.length - 1];
            if (!targetCard) return;

            var srcInputEl = targetCard.querySelector('.job-src-input');
            var destListEl = targetCard.querySelector('.job-dest-list');

            var inSource = false;
            if (srcInputEl) {
                var srcSection = srcInputEl.closest('.job-src-section');
                if (srcSection) {
                    var sr = srcSection.getBoundingClientRect();
                    var dropX = event.payload.position ? event.payload.position.x / dpr : 0;
                    inSource = dropX >= sr.left && dropX <= sr.right;
                }
            }

            if (inSource) {
                if (srcInputEl) {
                    srcInputEl.value = shortenPath(droppedPath);
                    var srcVi = targetCard.querySelector('.job-src-section .vol-info');
                    if (srcVi) updateSrcInfo(srcVi, srcInputEl.value);
                }
            } else if (destListEl) {
                var inputs = Array.from(destListEl.querySelectorAll('input[type="text"]'));
                var emptyInput = inputs.find(function(i) { return i.value.trim() === ''; });
                if (emptyInput) {
                    emptyInput.value = shortenPath(droppedPath);
                    var destItem = emptyInput.closest('.dest-item');
                    if (destItem) updateVolInfo(destItem.querySelector('.vol-info'), emptyInput.value);
                } else {
                    addDestRowToJob(destListEl, shortenPath(droppedPath));
                }
            }
        });

    } catch(e) {
        console.warn('Drag & drop not available:', e);
    }
})();

// ── Right panel resizer ───────────────────────────────────────────────────────
(function() {
    var resizer    = document.getElementById('right-resizer');
    var rightPanel = document.getElementById('right-panel');
    var panels     = document.getElementById('main-panels');
    var resizing   = false;

    resizer.addEventListener('mousedown', function(e) {
        resizing = true;
        resizer.classList.add('active');
        document.body.style.cursor     = 'col-resize';
        document.body.style.userSelect = 'none';
        e.preventDefault();
    });

    document.addEventListener('mousemove', function(e) {
        if (!resizing) return;
        var rect = panels.getBoundingClientRect();
        var maxW = panels.offsetWidth - 6 - 320;   /* keep a usable minimum width for the jobs panel */
        var newW = Math.max(150, Math.min(Math.max(150, maxW), rect.right - e.clientX));
        rightPanel.style.flex  = 'none';
        rightPanel.style.width = newW + 'px';
    });

    document.addEventListener('mouseup', function() {
        if (!resizing) return;
        resizing = false;
        resizer.classList.remove('active');
        document.body.style.cursor     = '';
        document.body.style.userSelect = '';
        /* Bake the dragged width into flex-basis so CSS takes over cleanly */
        var w = rightPanel.offsetWidth;
        rightPanel.style.flex  = '0 0 ' + w + 'px';
        rightPanel.style.width = '';
    });
})();

// ── Log panel toggle ──────────────────────────────────────────────────────────
(function() {
    var mainPanels   = document.getElementById('main-panels');
    var rightPanel   = document.getElementById('right-panel');
    var rightResizer = document.getElementById('right-resizer');
    var toggleBtn    = document.getElementById('log-toggle-btn');
    var savedRightW  = 0;
    var animTimer    = null;
    var isCollapsed  = false;
    var DURATION     = 280;
    var EASE         = 'cubic-bezier(0.4,0,0.2,1)';

    function setCollapsed(c, instant) {
        if (c === isCollapsed) return;
        isCollapsed = c;
        if (animTimer) { clearTimeout(animTimer); animTimer = null; }

        toggleBtn.title = c ? 'Show log panel' : 'Hide log panel';
        var T = DURATION + 'ms ' + EASE;

        if (c) {
            savedRightW = rightPanel.offsetWidth || 300;
            rightResizer.classList.add('hidden');

            rightPanel.style.transition = '';
            rightPanel.style.flex       = 'none';
            rightPanel.style.minWidth   = '0';
            rightPanel.style.width      = savedRightW + 'px';

            void rightPanel.offsetWidth;

            if (!instant) { rightPanel.style.transition = 'width ' + T; }
            rightPanel.style.width = '0px';

        } else {
            var targetW = savedRightW || 300;

            rightPanel.style.transition = '';
            rightPanel.style.flex       = 'none';
            rightPanel.style.minWidth   = '0';
            rightPanel.style.width      = '0px';

            void rightPanel.offsetWidth;

            if (!instant) { rightPanel.style.transition = 'width ' + T; }
            rightPanel.style.width = targetW + 'px';

            var cleanup = function() {
                rightResizer.classList.remove('hidden');
                /* Bake targetW into flex-basis to preserve user-resized width */
                rightPanel.style.flex       = '0 0 ' + targetW + 'px';
                rightPanel.style.width      = '';
                rightPanel.style.minWidth   = '';
                rightPanel.style.transition = '';
                animTimer = null;
            };
            if (instant) { cleanup(); }
            else { animTimer = setTimeout(cleanup, DURATION + 16); }
        }

        try { localStorage.setItem('bartleby_log_collapsed', c ? '1' : '0'); } catch(e) {}
    }

    toggleBtn.addEventListener('click', function() { setCollapsed(!isCollapsed); });

    try {
        if (localStorage.getItem('bartleby_log_collapsed') === '1') setCollapsed(true, true);
    } catch(e) {}
})();

// ── Comment modal ─────────────────────────────────────────────────────────────
(function() {
    var overlay    = document.getElementById('comment-overlay');
    var editor     = document.getElementById('comment-editor');
    var saveBtn    = document.getElementById('comment-save');
    var cancelBtn  = document.getElementById('comment-cancel');
    var activeCard = null;

    // Formatting toolbar: mousedown so focus stays in the editor
    document.querySelectorAll('.comment-fmt-btn').forEach(function(btn) {
        btn.addEventListener('mousedown', function(e) {
            e.preventDefault();
            document.execCommand(btn.dataset.cmd, false, null);
        });
    });

    window.openCommentModal = function(jobCard) {
        activeCard = jobCard;
        var locEl = document.getElementById('comment-location');
        if (locEl) locEl.value = jobCard.dataset.location || '';
        editor.innerHTML = jobCard.dataset.comment || '';
        var mhlEl = document.getElementById('mhl-comment-editor');
        if (mhlEl) mhlEl.value = jobCard.dataset.mhl_comment || '';
        overlay.classList.remove('hidden');
        // Small delay so the overlay is visible before focus fires
        setTimeout(function() { editor.focus(); }, 30);
    };

    function doSave() {
        if (!activeCard) return;
        var locEl = document.getElementById('comment-location');
        var loc   = locEl ? locEl.value.trim() : '';
        activeCard.dataset.location = loc;
        var html  = editor.innerHTML.trim();
        // Treat markup that resolves to no visible text as empty
        var plain = html.replace(/<[^>]+>/g, '').replace(/\s/g, '');
        if (!plain) html = '';
        activeCard.dataset.comment = html;
        var mhlEl = document.getElementById('mhl-comment-editor');
        var mhlComment = mhlEl ? mhlEl.value.trim() : '';
        activeCard.dataset.mhl_comment = mhlComment;
        var btn = activeCard.querySelector('.job-comment-btn');
        if (btn) btn.classList.toggle('has-comment', html.length > 0 || loc.length > 0 || mhlComment.length > 0);
        overlay.classList.add('hidden');
        activeCard = null;
    }

    saveBtn.addEventListener('click', doSave);

    cancelBtn.addEventListener('click', function() {
        overlay.classList.add('hidden');
        activeCard = null;
    });


    // Ctrl+Enter / Cmd+Enter saves
    editor.addEventListener('keydown', function(e) {
        if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
            e.preventDefault();
            doSave();
        }
    });
})();

// ══ FOLDER STRUCTURE — left side panel, templates, preview ═══════════════════

// ── Path / template helpers ───────────────────────────────────────────────────
function joinPath(a, b) {
    if (!a) return b || '';
    if (!b) return a;
    // Keep the separator style of the base path (Windows "D:\\Shoot").
    var sep = (a.indexOf('\\') >= 0 && a.indexOf('/') < 0) ? '\\' : '/';
    if (sep === '\\') b = b.replace(/\//g, '\\');
    return a.replace(/[\/\\]+$/, '') + sep + b.replace(/^[\/\\]+/, '');
}

// Characters refused by exFAT / NTFS / FAT32 (and control characters), which
// can come from a project title, a variable or a date format such as %H:%M.
function sanitizeSegment(seg) {
    return String(seg).replace(/[<>:"|?*\x00-\x1f]/g, '_')
                      .replace(/[. ]+$/, '');   // Windows drops trailing dots/spaces
}

// Replace %name tokens: the LONGEST known variable name wins (so %cam_a and
// %cam2 work, not only letters), case-insensitive. Unknown tokens are kept
// literally and reported through onUnknown.
function replaceVars(text, vars, onUnknown) {
    var names = Object.keys(vars).sort(function(x, y) { return y.length - x.length; });
    var out = '';
    var i = 0;
    while (i < text.length) {
        if (text[i] !== '%') { out += text[i++]; continue; }
        var rest = text.slice(i + 1).toLowerCase();
        var hit = null;
        for (var k = 0; k < names.length; k++) {
            if (names[k] && rest.indexOf(names[k]) === 0) { hit = names[k]; break; }
        }
        if (hit !== null) {
            out += onUnknown(text.substr(i, hit.length + 1), vars[hit]);
            i += hit.length + 1;
        } else {
            var m = /^[A-Za-z][A-Za-z0-9_-]*/.exec(text.slice(i + 1));
            if (m) { out += onUnknown('%' + m[0], null); i += m[0].length + 1; }
            else   { out += '%'; i++; }
        }
    }
    return out;
}

function baseName(p) {
    var s = String(p || '').replace(/[\/\\]+$/, '');
    var i = Math.max(s.lastIndexOf('/'), s.lastIndexOf('\\'));
    return i >= 0 ? s.slice(i + 1) : s;
}

function pad2(n) { return n < 10 ? '0' + n : '' + n; }

// Minimal strftime — supports the tokens a DIT folder name realistically uses.
function formatStrftime(fmt) {
    var d = new Date();
    // Day of year computed on UTC dates: local midnight-to-midnight spans are
    // 23 or 25 h around DST changes, which shifted %j by one between 00:00 and 01:00.
    var doy = Math.round((Date.UTC(d.getFullYear(), d.getMonth(), d.getDate()) -
                          Date.UTC(d.getFullYear(), 0, 0)) / 86400000);
    var map = {
        Y: '' + d.getFullYear(),
        y: ('' + d.getFullYear()).slice(-2),
        m: pad2(d.getMonth() + 1),
        d: pad2(d.getDate()),
        H: pad2(d.getHours()),
        M: pad2(d.getMinutes()),
        S: pad2(d.getSeconds()),
        j: ('00' + doy).slice(-3)
    };
    return String(fmt || '').replace(/%([A-Za-z%])/g, function(m, c) {
        if (c === '%') return '%';
        return (c in map) ? map[c] : m;
    });
}

// Expand #presetName references recursively (bounded depth). Unknown presets
// are recorded in `bad` and left literal.
function expandPresets(tmpl, presets, depth, bad) {
    if (depth > 8) return tmpl;
    return String(tmpl || '').replace(/#([A-Za-z0-9_-]+)/g, function(m, name) {
        var p = presets.find(function(pr) {
            return pr.name && pr.name.toLowerCase() === name.toLowerCase();
        });
        if (!p) { bad.push(m); return m; }
        return expandPresets(p.template, presets, depth + 1, bad);
    });
}

// Resolve a job's folder template into a relative path.
// Returns { path: "relative/path", bad: ["%foo", "#bar"] }.
function resolveTemplate(job) {
    var raw = (job && job.template ? job.template : '').trim();
    var bad = [];
    if (!raw) return { path: '', bad: bad };

    var presets = (currentSettings && currentSettings.folder_presets) || [];
    var tmpl = expandPresets(raw, presets, 0, bad);

    var jobvars = (job && job.jobvars) || {};
    var vars = {
        date:    formatStrftime((currentSettings && currentSettings.folder_var_date_format) || '%Y-%m-%d'),
        day:     (currentSettings && currentSettings.folder_shoot_day) || '',
        project: (currentSettings && currentSettings.project_title) || '',
    };
    ((currentSettings && currentSettings.folder_variables) || []).forEach(function(fv) {
        vars[fv.name.toLowerCase()] = jobvars[fv.name.toLowerCase()] || '';
    });

    var out = replaceVars(tmpl, vars, function(tok, value) {
        if (!value) { bad.push(tok); return tok; }
        return value;
    });

    out = out.replace(/\\/g, '/').replace(/\/+/g, '/').replace(/^\/+|\/+$/g, '');
    // Per folder level: no characters the destination file system refuses,
    // and no "." / ".." (the folder must stay inside the destination).
    out = out.split('/').filter(function(seg) {
        if (seg === '.' || seg === '..') { bad.push(seg); return false; }
        return true;
    }).map(sanitizeSegment).filter(function(seg) { return seg !== ''; }).join('/');
    bad = bad.filter(function(v, i) { return bad.indexOf(v) === i; });
    return { path: out, bad: bad };
}

function highlightBad(text, bad) {
    var html = escHtml(text);
    (bad || []).forEach(function(tok) {
        html = html.split(escHtml(tok)).join('<span class="tok-bad">' + escHtml(tok) + '</span>');
    });
    return html;
}

// Resolve a name-override template (checksum / report).
// Returns the resolved filename string, or '' if template is blank.
// Supports %date, %day, %project, %source (= baseName of source path).
// Unresolved tokens are left as-is. Result is sanitized (no path separators).
function resolveNameTemplate(template, srcName) {
    var raw = (template || '').trim();
    if (!raw) return '';
    var vars = {
        date:    formatStrftime((currentSettings && currentSettings.folder_var_date_format) || '%Y-%m-%d'),
        day:     (currentSettings && currentSettings.folder_shoot_day) || '',
        project: (currentSettings && currentSettings.project_title) || '',
        source:  srcName || '',
    };
    var out = replaceVars(raw, vars, function(tok, value) {
        return value === null ? tok : value;
    });
    return sanitizeSegment(out.replace(/[\/\\]/g, '_').trim());
}

// ── Job selection ─────────────────────────────────────────────────────────────
var selectedJobCard = null;

function setSelectedJob(card) {
    selectedJobCard = card;
    jobsContainer.querySelectorAll('.job-group').forEach(function(c) {
        c.classList.toggle('job-selected', c === card);
    });
}

// Sync the per-job template text field from card.dataset.template (e.g. after popup OK/cancel).
function syncJobTemplateInput(card) {
    if (!card) return;
    var inp = card.querySelector('.job-template-input');
    if (inp) inp.value = card.dataset.template || '';
}

// Refresh the preview tab when jobs/destinations change.
jobsContainer.addEventListener('input', function() { refreshPreviewSoon(); });

// ── Template field autocomplete ───────────────────────────────────────────────
(function() {
    var acEl        = document.getElementById('tmpl-ac');
    var acBlurTimer = null;
    var acPending   = false; // true while showing value sub-list for a variable

    function hide() {
        acEl.classList.add('hidden');
        acEl.innerHTML = '';
        acPending = false;
    }

    function position(input) {
        var r = input.getBoundingClientRect();
        acEl.style.left     = r.left + 'px';
        acEl.style.top      = (r.bottom + 2) + 'px';
        acEl.style.minWidth = r.width + 'px';
    }

    function show(input, items, onSelect) {
        acEl.innerHTML = '';
        if (!items.length) { hide(); return; }
        items.forEach(function(item) {
            var btn = document.createElement('button');
            btn.className   = 'tmpl-ac-item';
            btn.textContent = item;
            btn.addEventListener('mousedown', function(e) {
                e.preventDefault(); // block blur so click registers
                onSelect(item);
            });
            acEl.appendChild(btn);
        });
        position(input);
        acEl.classList.remove('hidden');
    }

    // Return { trigger, word, start, end } for a '#' or '%' token at the cursor,
    // or null if the cursor isn't inside such a token.
    function tokenAtCursor(input) {
        var val = input.value;
        var pos = input.selectionStart;
        var i = pos - 1;
        while (i >= 0 && /[A-Za-z0-9_-]/.test(val[i])) i--;
        if (i < 0 || (val[i] !== '#' && val[i] !== '%')) return null;
        return { trigger: val[i], word: val.slice(i + 1, pos), start: i, end: pos };
    }

    // Replace the token at [start,end) with text; return the new [start,end).
    function replaceToken(input, text, start, end) {
        var v = input.value;
        input.value = v.slice(0, start) + text + v.slice(end);
        var newEnd = start + text.length;
        input.setSelectionRange(newEnd, newEnd);
        return { start: start, end: newEnd };
    }

    function getAllVars() {
        var builtins = ['%date', '%day', '%project'];
        var custom = ((currentSettings && currentSettings.folder_variables) || [])
            .map(function(fv) { return '%' + fv.name; });
        return builtins.concat(custom);
    }

    function updateCard(input, jobCard) {
        jobCard.dataset.template = input.value;
        var sb = jobCard.querySelector('.job-structure-btn');
        if (sb) sb.classList.toggle('has-structure', !!input.value.trim());
        refreshPreviewSoon();
    }

    function handleInput(input, jobCard) {
        if (acPending) return;
        var token = tokenAtCursor(input);
        if (!token) { hide(); return; }
        var presets = (currentSettings && currentSettings.folder_presets) || [];
        var q = token.word.toLowerCase();

        if (token.trigger === '#') {
            var names = presets
                .filter(function(p) { return p.name && p.name.toLowerCase().indexOf(q) === 0; })
                .map(function(p) { return '#' + p.name; });
            show(input, names, function(item) {
                replaceToken(input, item, token.start, token.end);
                hide();
                updateCard(input, jobCard);
            });
        } else {
            var allVars = getAllVars().filter(function(v) {
                return v.toLowerCase().indexOf('%' + q) === 0;
            });
            show(input, allVars, function(item) {
                var pos = replaceToken(input, item, token.start, token.end);
                var varName = item.slice(1).toLowerCase();
                var fv = ((currentSettings && currentSettings.folder_variables) || [])
                    .find(function(v) { return v.name.toLowerCase() === varName; });
                var values = fv ? (fv.values || []) : [];
                if (values.length) {
                    acPending = true;
                    show(input, values, function(val) {
                        var v = input.value;
                        input.value = v.slice(0, pos.start) + val + v.slice(pos.end);
                        var newPos = pos.start + val.length;
                        input.setSelectionRange(newPos, newPos);
                        hide();
                        updateCard(input, jobCard);
                    });
                } else {
                    hide();
                    updateCard(input, jobCard);
                }
            });
        }
    }

    window.attachTemplateAutocomplete = function(input, jobCard) {
        input.addEventListener('input', function() {
            updateCard(input, jobCard);
            handleInput(input, jobCard);
        });

        input.addEventListener('blur', function() {
            acBlurTimer = setTimeout(hide, 160);
        });
        input.addEventListener('focus', function() {
            if (acBlurTimer) { clearTimeout(acBlurTimer); acBlurTimer = null; }
        });
        input.addEventListener('keydown', function(e) {
            if (acEl.classList.contains('hidden')) return;
            var items  = acEl.querySelectorAll('.tmpl-ac-item');
            var active = acEl.querySelector('.tmpl-ac-item.ac-active');
            var idx = -1;
            items.forEach(function(it, i) { if (it === active) idx = i; });
            if (e.key === 'ArrowDown') {
                e.preventDefault();
                if (active) active.classList.remove('ac-active');
                (items[idx + 1] || items[0]).classList.add('ac-active');
            } else if (e.key === 'ArrowUp') {
                e.preventDefault();
                if (active) active.classList.remove('ac-active');
                (items[idx - 1] || items[items.length - 1]).classList.add('ac-active');
            } else if (e.key === 'Enter' && active) {
                e.preventDefault();
                active.dispatchEvent(new MouseEvent('mousedown'));
            } else if (e.key === 'Escape') {
                hide();
            }
        });
    };
})();

// ── Side panel toggle ─────────────────────────────────────────────────────────
(function() {
    var sidePanel   = document.getElementById('side-panel');
    var leftResizer = document.getElementById('left-resizer');
    var toggleBtn   = document.getElementById('side-toggle-btn');
    var DURATION    = 280;
    var EASE        = 'cubic-bezier(0.4,0,0.2,1)';
    var isOpen      = false;
    var savedW      = 270;
    var animTimer   = null;

    try {
        var sw = parseInt(localStorage.getItem('bartleby_side_width'), 10);
        if (sw && sw > 140) savedW = sw;
    } catch(e) {}

    function setOpen(open, instant) {
        if (open === isOpen) return;
        isOpen = open;
        if (animTimer) { clearTimeout(animTimer); animTimer = null; }
        toggleBtn.classList.toggle('active', open);
        toggleBtn.title = open ? 'Hide explorer panel' : 'Show explorer panel';
        var T = DURATION + 'ms ' + EASE;

        if (open) {
            leftResizer.classList.remove('hidden');
            sidePanel.style.transition = '';
            sidePanel.style.flex = 'none';
            sidePanel.style.minWidth = '0';
            sidePanel.style.width = '0px';
            void sidePanel.offsetWidth;
            if (!instant) sidePanel.style.transition = 'width ' + T;
            sidePanel.style.width = savedW + 'px';
            var done = function() {
                sidePanel.style.flex = '0 0 ' + savedW + 'px';
                sidePanel.style.width = '';
                sidePanel.style.minWidth = '';
                sidePanel.style.transition = '';
                animTimer = null;
            };
            if (instant) done(); else animTimer = setTimeout(done, DURATION + 16);
            loadVolumes();
        } else {
            savedW = sidePanel.offsetWidth || savedW;
            try { localStorage.setItem('bartleby_side_width', String(savedW)); } catch(e) {}
            leftResizer.classList.add('hidden');
            sidePanel.style.transition = '';
            sidePanel.style.flex = 'none';
            sidePanel.style.minWidth = '0';
            sidePanel.style.width = savedW + 'px';
            void sidePanel.offsetWidth;
            if (!instant) sidePanel.style.transition = 'width ' + T;
            sidePanel.style.width = '0px';
        }
        try { localStorage.setItem('bartleby_side_open', open ? '1' : '0'); } catch(e) {}
    }

    toggleBtn.addEventListener('click', function() { setOpen(!isOpen); });

    leftResizer.classList.add('hidden');
    try {
        if (localStorage.getItem('bartleby_side_open') === '1') setOpen(true, true);
    } catch(e) {}
})();

// ── Left resizer ──────────────────────────────────────────────────────────────
(function() {
    var resizer   = document.getElementById('left-resizer');
    var sidePanel = document.getElementById('side-panel');
    var panels    = document.getElementById('main-panels');
    var resizing  = false;

    resizer.addEventListener('mousedown', function(e) {
        resizing = true;
        resizer.classList.add('active');
        document.body.style.cursor     = 'col-resize';
        document.body.style.userSelect = 'none';
        e.preventDefault();
    });
    document.addEventListener('mousemove', function(e) {
        if (!resizing) return;
        var rect = panels.getBoundingClientRect();
        var newW = Math.max(160, Math.min(480, e.clientX - rect.left));
        sidePanel.style.flex  = 'none';
        sidePanel.style.width = newW + 'px';
    });
    document.addEventListener('mouseup', function() {
        if (!resizing) return;
        resizing = false;
        resizer.classList.remove('active');
        document.body.style.cursor     = '';
        document.body.style.userSelect = '';
        var w = sidePanel.offsetWidth;
        sidePanel.style.flex  = '0 0 ' + w + 'px';
        sidePanel.style.width = '';
        try { localStorage.setItem('bartleby_side_width', String(w)); } catch(e) {}
    });
})();

// ── Side panel tabs ───────────────────────────────────────────────────────────
function switchSideTab(tab) {
    document.querySelectorAll('.side-tab-btn').forEach(function(b) {
        b.classList.toggle('active', b.dataset.stab === tab);
    });
    document.querySelectorAll('.side-tab-body').forEach(function(p) {
        p.classList.add('hidden');
    });
    var body = document.getElementById('sbody-' + tab);
    if (body) body.classList.remove('hidden');
    if (tab === 'preview') refreshPreview();
}
document.querySelectorAll('.side-tab-btn').forEach(function(btn) {
    btn.addEventListener('click', function() { switchSideTab(btn.dataset.stab); });
});

// ── Explorer tree (lazy loading) ──────────────────────────────────────────────
// Signature of the mounted-volume set, used to detect plug/unplug events.
var lastVolumeSig = null;
function volumeSig(vols) {
    return (vols || []).map(function(v) { return v.path; }).sort().join('\n');
}

function renderVolumes(vols) {
    var tree = document.getElementById('explorer-tree');
    tree.innerHTML = '';
    if (!vols || !vols.length) {
        tree.innerHTML = '<div class="tree-empty-msg">No volumes found.</div>';
        return;
    }
    vols.forEach(function(v) {
        tree.appendChild(buildTreeNode(v.path, v.name, true, v.media_type, true));
    });
}

async function loadVolumes() {
    var tree = document.getElementById('explorer-tree');
    tree.innerHTML = '<div class="tree-loading-msg">Loading volumes…</div>';
    var vols;
    try { vols = await invoke('list_volumes'); }
    catch(e) { tree.innerHTML = '<div class="tree-empty-msg">Could not list volumes.</div>'; return; }
    lastVolumeSig = volumeSig(vols);
    renderVolumes(vols);
}

// Re-fetch the volume list and rebuild the tree ONLY if a disk was plugged or
// removed. This keeps any folders the user has expanded intact during normal
// focus changes, while still surfacing drives mounted after Bartleby started.
async function refreshVolumesIfChanged() {
    if (!explorerPanelOpen()) return;
    var vols;
    try { vols = await invoke('list_volumes'); } catch(e) { return; }
    var sig = volumeSig(vols);
    if (sig === lastVolumeSig) return;
    lastVolumeSig = sig;
    renderVolumes(vols);
}

// The explorer panel is "open" when the side panel has width and its Explorer
// tab is the active one.
function explorerPanelOpen() {
    var panel = document.getElementById('side-panel');
    var body  = document.getElementById('sbody-explorer');
    return !!panel && panel.offsetWidth > 40 && !!body && !body.classList.contains('hidden');
}

// Manual refresh button + auto-refresh when the window regains focus.
(function setupVolumeRefresh() {
    var btn = document.getElementById('explorer-refresh');
    if (btn) btn.addEventListener('click', function() { loadVolumes(); });
    window.addEventListener('focus', function() { refreshVolumesIfChanged(); });
})();

// Maps a volume's media type to its explorer icon.
function volumeIcon(mediaType) {
    switch ((mediaType || '').toLowerCase()) {
        case 'hdd':   return 'ico-hard-drive';
        case 'ssd':   return 'ico-disk-ssd';
        case 'nvme':  return 'ico-disk-nvme';
        case 'sd':    return 'ico-card-sd';
        case 'flash': return 'ico-usb';
        default:      return 'ico-hard-drive';
    }
}

// `parent` is the folder holding this entry: { path, childrenEl, chevron }
// (null for a volume). Renaming or deleting an entry reloads its parent.
function buildTreeNode(path, name, isVolume, mediaType, isDir, parent) {
    var node = document.createElement('div');
    node.className = 'tree-node';

    var row = document.createElement('div');
    row.className = 'tree-row' + (isVolume ? ' is-volume' : '') + (isDir ? '' : ' is-file');
    row.dataset.path = path;

    var chevron = document.createElement('span');
    chevron.className = 'tree-chevron' + (isDir ? '' : ' empty');
    chevron.innerHTML = '<svg><use href="#ico-chevron-right"/></svg>';

    var labelEl = document.createElement('span');
    labelEl.className = 'tree-label';
    labelEl.textContent = (isVolume && mediaType) ? (name + ' · ' + mediaType) : name;
    labelEl.title = path;

    var iconId = isVolume ? volumeIcon(mediaType) : (isDir ? 'ico-folder' : 'ico-file');
    row.appendChild(chevron);
    row.insertAdjacentHTML('beforeend',
        '<svg class="tree-icon"><use href="#' + iconId + '"/></svg>');
    row.appendChild(labelEl);

    var children = document.createElement('div');
    children.className = 'tree-children';

    node.appendChild(row);
    node.appendChild(children);

    var entry = {
        path: path, name: name, node: node, row: row, labelEl: labelEl,
        childrenEl: children, chevron: chevron,
        isDir: isDir, isVolume: isVolume, parent: parent,
        loaded: false,
    };
    row._entry = entry;

    if (isDir) {
        chevron.addEventListener('click', function(e) { e.stopPropagation(); toggleTreeEntry(entry); });
    } else {
        row.addEventListener('dblclick', function() { explorerOpen(entry); });
    }
    // Single click selects; on a folder it also expands or collapses it, as
    // before (the explorer is mostly used to pick folders).
    row.addEventListener('click', function() {
        selectTreeEntry(entry);
        if (isDir) toggleTreeEntry(entry);
    });
    row.addEventListener('contextmenu', function(e) {
        e.preventDefault();
        selectTreeEntry(entry);
        showExplorerCtxMenu(e.clientX, e.clientY, entry);
    });

    return node;
}

function toggleTreeEntry(entry) {
    if (entry.node.classList.contains('expanded')) {
        entry.node.classList.remove('expanded');
        return;
    }
    entry.node.classList.add('expanded');
    if (!entry.loaded) {
        entry.loaded = true;
        loadChildren(entry.path, entry.childrenEl, entry.chevron);
    }
}

// Selected explorer entry: target of F2, Delete, Enter, Ctrl+C.
var selectedTreeEntry = null;
function selectTreeEntry(entry) {
    if (selectedTreeEntry && selectedTreeEntry.row) selectedTreeEntry.row.classList.remove('selected');
    selectedTreeEntry = entry;
    if (entry) entry.row.classList.add('selected');
}

async function loadChildren(path, childrenEl, chevron) {
    chevron.classList.add('loading');
    childrenEl.innerHTML = '';
    var subs;
    try { subs = await invoke('list_dir', { path: path }); }
    catch(e) {
        chevron.classList.remove('loading');
        childrenEl.innerHTML = '<div class="tree-empty-msg">Cannot read folder.</div>';
        return;
    }
    chevron.classList.remove('loading');
    if (!subs || !subs.length) {
        childrenEl.innerHTML = '<div class="tree-empty-msg">empty</div>';
        return;
    }
    var parent = { path: path, childrenEl: childrenEl, chevron: chevron };
    subs.forEach(function(s) {
        childrenEl.appendChild(buildTreeNode(s.path, s.name, false, '', s.is_dir, parent));
    });
}

// Reloads a folder's content, keeping its expanded sub-folders open.
async function reloadTreeFolder(folder) {
    if (!folder) { loadVolumes(); return; }
    var open = Array.from(folder.childrenEl.querySelectorAll('.tree-node.expanded > .tree-row'))
        .map(function(r) { return r.dataset.path; });
    var selected = selectedTreeEntry && selectedTreeEntry.path;
    if ('loaded' in folder) folder.loaded = true;
    await loadChildren(folder.path, folder.childrenEl, folder.chevron);
    // Expand again, outermost first (children are loaded by each toggle).
    for (var i = 0; i < open.length; i++) {
        var row = treeRowFor(folder.childrenEl, open[i]);
        if (row && !row._entry.node.classList.contains('expanded')) {
            row._entry.node.classList.add('expanded');
            row._entry.loaded = true;
            await loadChildren(row._entry.path, row._entry.childrenEl, row._entry.chevron);
        }
    }
    var sel = selected && treeRowFor(folder.childrenEl, selected);
    if (sel) selectTreeEntry(sel._entry);
}

function treeRowFor(container, path) {
    return Array.from(container.querySelectorAll('.tree-row'))
        .find(function(r) { return r.dataset.path === path; }) || null;
}

// ── Explorer context menu ─────────────────────────────────────────────────────
var explorerCtxTarget = null;

function showExplorerCtxMenu(x, y, entry) {
    var menu = document.getElementById('explorer-ctx-menu');
    explorerCtxTarget = entry;
    var hasJob = !!selectedJobCard;
    // Folder-only actions are hidden on files.
    menu.querySelectorAll('[data-for="dir"]').forEach(function(el) {
        el.classList.toggle('hidden', !entry.isDir);
    });
    menu.querySelector('[data-act="set-source"]').disabled = !hasJob || copyInProgress;
    menu.querySelector('[data-act="add-dest"]').disabled   = !hasJob || copyInProgress;
    // Volumes cannot be renamed or deleted; nothing is renamed or deleted
    // while a copy runs (the engine may be reading or writing it).
    var fixed = entry.isVolume || copyInProgress;
    menu.querySelector('[data-act="rename"]').disabled = fixed;
    menu.querySelector('[data-act="trash"]').disabled  = fixed;
    menu.classList.remove('hidden');
    menu.style.left = x + 'px';
    menu.style.top  = y + 'px';
    var r = menu.getBoundingClientRect();
    if (r.right  > window.innerWidth)  menu.style.left = (window.innerWidth  - r.width  - 6) + 'px';
    if (r.bottom > window.innerHeight) menu.style.top  = (window.innerHeight - r.height - 6) + 'px';
}

function hideExplorerCtxMenu() {
    document.getElementById('explorer-ctx-menu').classList.add('hidden');
}

document.addEventListener('click', function(e) {
    var menu = document.getElementById('explorer-ctx-menu');
    if (!menu.classList.contains('hidden') && !menu.contains(e.target)) hideExplorerCtxMenu();
});
document.addEventListener('contextmenu', function(e) {
    var menu = document.getElementById('explorer-ctx-menu');
    if (!menu.classList.contains('hidden') && !menu.contains(e.target) &&
        !e.target.closest('#explorer-tree')) {
        hideExplorerCtxMenu();
    }
});
document.addEventListener('keydown', function(e) {
    if (e.key === 'Escape') hideExplorerCtxMenu();
});

// Keyboard, when the explorer has the focus (click on an entry).
document.getElementById('explorer-tree').addEventListener('keydown', function(e) {
    var entry = selectedTreeEntry;
    if (!entry || e.target.tagName === 'INPUT') return;
    var act = null;
    if (e.key === 'F2') act = 'rename';
    else if (e.key === 'Delete') act = 'trash';
    else if (e.key === 'Enter') act = 'open';
    else if (e.key === 'F5') act = 'refresh';
    else if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === 'c') act = 'copy-path';
    else if (e.key === 'ArrowDown' || e.key === 'ArrowUp') {
        var rows = Array.from(document.querySelectorAll('#explorer-tree .tree-row'))
            .filter(function(r) { return r.offsetParent !== null; });
        var i = rows.indexOf(entry.row) + (e.key === 'ArrowDown' ? 1 : -1);
        if (rows[i]) { selectTreeEntry(rows[i]._entry); rows[i].scrollIntoView({ block: 'nearest' }); }
        e.preventDefault();
        return;
    } else if ((e.key === 'ArrowRight' || e.key === 'ArrowLeft') && entry.isDir) {
        var expanded = entry.node.classList.contains('expanded');
        if ((e.key === 'ArrowRight') !== expanded) toggleTreeEntry(entry);
        e.preventDefault();
        return;
    }
    if (!act) return;
    e.preventDefault();
    if (act === 'refresh' && !entry.isDir) { reloadTreeFolder(entry.parent); return; }
    runExplorerAction(act, entry);
});

function ctxSetSource(path) {
    if (!selectedJobCard) return;
    var srcEl = selectedJobCard.querySelector('.job-src-input');
    if (!srcEl) return;
    srcEl.value = shortenPath(path);
    var vi = selectedJobCard.querySelector('.job-src-section .vol-info');
    if (vi) updateSrcInfo(vi, srcEl.value);
    refreshPreviewSoon();
}

function ctxAddDest(path) {
    if (!selectedJobCard) return;
    var destListEl = selectedJobCard.querySelector('.job-dest-list');
    if (!destListEl) return;
    var inputs = Array.from(destListEl.querySelectorAll('input[type="text"]'));
    var empty = inputs.find(function(i) { return i.value.trim() === ''; });
    if (empty) {
        empty.value = shortenPath(path);
        var di = empty.closest('.dest-item');
        if (di) updateVolInfo(di.querySelector('.vol-info'), empty.value);
    } else {
        addDestRowToJob(destListEl, shortenPath(path));
    }
    refreshPreviewSoon();
}

function ctxNewFolder(target) {
    target.node.classList.add('expanded');
    var childrenEl = target.childrenEl;
    var existing = childrenEl.querySelector('.tree-newfolder-row');
    if (existing) existing.remove();

    var row = document.createElement('div');
    row.className = 'tree-newfolder-row';
    var input = document.createElement('input');
    input.type = 'text';
    input.placeholder = 'New folder name…';
    input.spellcheck = false;
    row.appendChild(input);
    childrenEl.insertBefore(row, childrenEl.firstChild);
    input.focus();

    var done = false;
    function commit() {
        if (done) return;
        var name = input.value.trim();
        if (!name) { row.remove(); return; }
        done = true;
        invoke('create_folder', { path: joinPath(target.path, name) }).then(function() {
            reloadTreeFolder(target);
        }).catch(function(err) {
            done = false;
            alert('Could not create folder: ' + err);
            input.focus();
        });
    }
    input.addEventListener('keydown', function(e) {
        if (e.key === 'Enter')      { e.preventDefault(); commit(); }
        else if (e.key === 'Escape') { done = true; row.remove(); }
    });
    input.addEventListener('blur', function() { setTimeout(commit, 0); });
}

function explorerOpen(entry) {
    invoke('open_path', { path: entry.path }).catch(function(err) {
        showChoice('Cannot open', String(err), [{ label: 'OK', value: true, kind: 'suggested' }]);
    });
}

function explorerReveal(entry) {
    invoke('reveal_path', { path: entry.path }).catch(function(err) {
        showChoice('Cannot show in file manager', String(err), [{ label: 'OK', value: true, kind: 'suggested' }]);
    });
}

// Copies text to the clipboard (falls back to execCommand where the
// Clipboard API is not allowed).
function copyText(text) {
    if (navigator.clipboard && navigator.clipboard.writeText) {
        return navigator.clipboard.writeText(text).catch(function() { copyTextFallback(text); });
    }
    copyTextFallback(text);
    return Promise.resolve();
}
function copyTextFallback(text) {
    var ta = document.createElement('textarea');
    ta.value = text;
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.select();
    try { document.execCommand('copy'); } catch(e) {}
    ta.remove();
}

// Inline rename: the label becomes a text field. Enter renames, Escape or
// leaving the field without a change cancels.
function explorerRename(entry) {
    if (entry.isVolume || copyInProgress) return;
    if (entry.row.querySelector('.tree-rename-input')) return;
    var input = document.createElement('input');
    input.type = 'text';
    input.className = 'tree-rename-input';
    input.value = entry.name;
    input.spellcheck = false;
    entry.labelEl.classList.add('hidden');
    entry.row.appendChild(input);
    input.focus();
    // Select the name without its extension, as file managers do.
    var dot = entry.isDir ? -1 : entry.name.lastIndexOf('.');
    input.setSelectionRange(0, dot > 0 ? dot : entry.name.length);

    var done = false;
    function finish() {
        done = true;
        input.remove();
        entry.labelEl.classList.remove('hidden');
        document.getElementById('explorer-tree').focus();
    }
    function commit() {
        if (done) return;
        var name = input.value.trim();
        if (!name || name === entry.name) { finish(); return; }
        done = true;
        invoke('rename_path', { path: entry.path, newName: name }).then(function(newPath) {
            input.remove();
            entry.labelEl.classList.remove('hidden');
            if (selectedTreeEntry === entry) selectedTreeEntry = { path: newPath };
            return reloadTreeFolder(entry.parent).then(function() {
                document.getElementById('explorer-tree').focus();
            });
        }).catch(function(err) {
            done = false;
            showChoice('Cannot rename', String(err), [{ label: 'OK', value: true, kind: 'suggested' }])
                .then(function() { input.focus(); });
        });
    }
    input.addEventListener('keydown', function(e) {
        e.stopPropagation();
        if (e.key === 'Enter')       { e.preventDefault(); commit(); }
        else if (e.key === 'Escape') { e.preventDefault(); finish(); }
    });
    input.addEventListener('click',    function(e) { e.stopPropagation(); });
    input.addEventListener('dblclick', function(e) { e.stopPropagation(); });
    input.addEventListener('blur', function() {
        // An error dialog takes the focus: keep the field.
        setTimeout(function() {
            if (!done && document.getElementById('confirm-overlay').classList.contains('hidden')) commit();
        }, 0);
    });
}

async function explorerTrash(entry) {
    if (entry.isVolume || copyInProgress) return;
    var what = entry.isDir ? 'the folder “' + entry.name + '” and everything in it'
                           : '“' + entry.name + '”';
    var ok = await confirmDialog('Move to Trash',
        'Move ' + what + ' to the Trash?\n\n' + entry.path +
        '\n\nIt can be restored from the system Trash.',
        'Move to Trash', 'Cancel', true);
    if (!ok) return;
    try {
        await invoke('trash_paths', { paths: [entry.path] });
    } catch(err) {
        showChoice('Cannot move to Trash', String(err), [{ label: 'OK', value: true, kind: 'suggested' }]);
        return;
    }
    if (selectedTreeEntry === entry) selectedTreeEntry = null;
    await reloadTreeFolder(entry.parent);
}

function runExplorerAction(act, entry) {
    if      (act === 'open')       explorerOpen(entry);
    else if (act === 'reveal')     explorerReveal(entry);
    else if (act === 'set-source') ctxSetSource(entry.path);
    else if (act === 'add-dest')   ctxAddDest(entry.path);
    else if (act === 'new-folder') {
        // Show the folder's content around the new name.
        if (entry.loaded) { ctxNewFolder(entry); return; }
        entry.loaded = true;
        loadChildren(entry.path, entry.childrenEl, entry.chevron).then(function() { ctxNewFolder(entry); });
    }
    else if (act === 'rename')     explorerRename(entry);
    else if (act === 'copy-path')  copyText(entry.path);
    else if (act === 'refresh')    reloadTreeFolder(entry.isDir ? entry : entry.parent);
    else if (act === 'trash')      explorerTrash(entry);
}

document.querySelectorAll('#explorer-ctx-menu .ctx-item').forEach(function(item) {
    item.addEventListener('click', function() {
        var entry = explorerCtxTarget;
        hideExplorerCtxMenu();
        if (item.disabled || !entry) return;
        runExplorerAction(item.dataset.act, entry);
    });
});

// ── Job context menu (status) ──────────────────────────────────────────────────
var jobCtxTarget = null;

function showJobCtxMenu(x, y, card) {
    if (copyInProgress) return;   // don't let status be changed mid-queue
    var menu = document.getElementById('job-ctx-menu');
    jobCtxTarget = card;
    var status = card.dataset.status || 'idle';
    menu.querySelector('[data-act="reset"]').disabled = (status === 'idle');
    menu.classList.remove('hidden');
    menu.style.left = x + 'px';
    menu.style.top  = y + 'px';
    var r = menu.getBoundingClientRect();
    if (r.right  > window.innerWidth)  menu.style.left = (window.innerWidth  - r.width  - 6) + 'px';
    if (r.bottom > window.innerHeight) menu.style.top  = (window.innerHeight - r.height - 6) + 'px';
}

function hideJobCtxMenu() {
    document.getElementById('job-ctx-menu').classList.add('hidden');
    jobCtxTarget = null;
}

document.addEventListener('click', function(e) {
    var menu = document.getElementById('job-ctx-menu');
    if (!menu.classList.contains('hidden') && !menu.contains(e.target)) hideJobCtxMenu();
});
document.addEventListener('keydown', function(e) {
    if (e.key === 'Escape') hideJobCtxMenu();
});

document.querySelectorAll('#job-ctx-menu .ctx-item').forEach(function(item) {
    item.addEventListener('click', function() {
        if (item.disabled || !jobCtxTarget) { hideJobCtxMenu(); return; }
        var act = item.dataset.act;
        if (act === 'reset') setJobStatus(jobCtxTarget, 'idle');
        hideJobCtxMenu();
    });
});

// ── Per-job structure popup ───────────────────────────────────────────────────
(function() {
    var overlay     = document.getElementById('structure-overlay');
    var presetSel   = document.getElementById('structure-preset');
    var tmplInput   = document.getElementById('structure-template');
    var varDrops    = document.getElementById('structure-var-dropdowns');
    var previewEl   = document.getElementById('structure-preview');
    var okBtn       = document.getElementById('structure-popup-ok');
    var cancelBtn   = document.getElementById('structure-popup-cancel');
    var clearBtn    = document.getElementById('structure-clear');
    var activeCard  = null;

    function getJobvars() {
        var jv = {};
        varDrops.querySelectorAll('select').forEach(function(sel) {
            if (sel.value) jv[sel.dataset.varname] = sel.value;
        });
        return jv;
    }

    function refresh() {
        var res = resolveTemplate({ template: tmplInput.value, jobvars: getJobvars() });
        if (!res.path && !res.bad.length) {
            previewEl.textContent = '(no template — destination used as-is)';
        } else {
            previewEl.innerHTML = highlightBad('…/' + res.path + '/', res.bad);
        }
    }

    window.openStructurePopup = function(jobCard) {
        activeCard = jobCard;
        var presets = (currentSettings && currentSettings.folder_presets) || [];
        presetSel.innerHTML = '';
        var none = document.createElement('option');
        none.value = ''; none.textContent = '— Custom template —';
        presetSel.appendChild(none);
        presets.forEach(function(p) {
            var o = document.createElement('option');
            o.value = '#' + p.name; o.textContent = '#' + p.name;
            presetSel.appendChild(o);
        });
        tmplInput.value = jobCard.dataset.template || '';
        presetSel.value = presets.some(function(p) { return '#' + p.name === tmplInput.value; })
            ? tmplInput.value : '';

        // Build per-variable dropdowns from settings
        var savedJv = {};
        try { savedJv = JSON.parse(jobCard.dataset.jobvars || '{}'); } catch(e) {}
        varDrops.innerHTML = '';
        ((currentSettings && currentSettings.folder_variables) || []).forEach(function(fv) {
            if (!fv.values || !fv.values.length) return;
            var label = document.createElement('label');
            label.className = 'struct-field';
            var span = document.createElement('span');
            span.className = 'struct-field-label';
            span.textContent = '%' + fv.name;
            var sel = document.createElement('select');
            sel.className = 'modal-input';
            sel.dataset.varname = fv.name.toLowerCase();
            var ph = document.createElement('option');
            ph.value = ''; ph.textContent = '— ' + fv.name + ' —';
            sel.appendChild(ph);
            fv.values.forEach(function(val) {
                var o = document.createElement('option');
                o.value = val; o.textContent = val;
                sel.appendChild(o);
            });
            sel.value = savedJv[fv.name.toLowerCase()] || '';
            sel.addEventListener('change', refresh);
            label.appendChild(span);
            label.appendChild(sel);
            varDrops.appendChild(label);
        });

        refresh();
        overlay.classList.remove('hidden');
    };

    presetSel.addEventListener('change', function() {
        if (presetSel.value) tmplInput.value = presetSel.value;
        refresh();
    });
    tmplInput.addEventListener('input', function() {
        if (presetSel.value && tmplInput.value !== presetSel.value) presetSel.value = '';
        refresh();
    });

    okBtn.addEventListener('click', function() {
        if (!activeCard) return;
        var tmpl = tmplInput.value.trim();
        activeCard.dataset.template = tmpl;
        activeCard.dataset.jobvars  = JSON.stringify(getJobvars());
        var btn = activeCard.querySelector('.job-structure-btn');
        if (btn) btn.classList.toggle('has-structure', tmpl.length > 0);
        syncJobTemplateInput(activeCard);
        overlay.classList.add('hidden');
        activeCard = null;
        refreshPreviewSoon();
    });
    clearBtn.addEventListener('click', function() {
        tmplInput.value = ''; presetSel.value = '';
        varDrops.querySelectorAll('select').forEach(function(s) { s.value = ''; });
        refresh();
    });
    cancelBtn.addEventListener('click', function() {
        syncJobTemplateInput(activeCard);
        overlay.classList.add('hidden');
        activeCard = null;
    });
})();

// ── Per-job report settings popup ────────────────────────────────────────────
(function() {
    var overlay    = document.getElementById('report-settings-overlay');
    var csInput    = document.getElementById('rset-checksum-name');
    var rptInput   = document.getElementById('rset-report-name');
    var subInput   = document.getElementById('rset-report-subfolder');
    var colsBox    = document.getElementById('rset-columns');
    var okBtn      = document.getElementById('rset-ok');
    var cancelBtn  = document.getElementById('rset-cancel');
    var activeCard = null;

    window.openReportSettingsPopup = function(jobCard) {
        activeCard = jobCard;
        csInput.value  = jobCard.dataset.checksumName    || '';
        rptInput.value = jobCard.dataset.reportName      || '';
        subInput.value = jobCard.dataset.reportSubfolder || '';
        setColumnToggles(colsBox, jobColumns(jobCard) || defaultColumns());
        overlay.classList.remove('hidden');
        csInput.focus();
    };

    function commit() {
        if (!activeCard) return;
        activeCard.dataset.checksumName    = csInput.value.trim();
        activeCard.dataset.reportName      = rptInput.value.trim();
        activeCard.dataset.reportSubfolder = subInput.value.trim();
        var btn = activeCard.querySelector('.job-report-settings-btn');
        // Only a set that differs from the defaults is kept: the others keep
        // following Settings → Report tweaks.
        var columns = readColumnToggles(colsBox);
        var defaults = defaultColumns();
        var ownColumns = Object.keys(columns).some(function(k) { return columns[k] !== defaults[k]; });
        if (ownColumns) activeCard.dataset.columns = JSON.stringify(columns);
        else            delete activeCard.dataset.columns;
        var hasCustom = csInput.value.trim() || rptInput.value.trim() || subInput.value.trim() || ownColumns;
        if (btn) btn.classList.toggle('has-structure', !!hasCustom);
        overlay.classList.add('hidden');
        activeCard = null;
    }

    document.getElementById('rset-columns-reset').addEventListener('click', function() {
        setColumnToggles(colsBox, defaultColumns());
    });
    okBtn.addEventListener('click', commit);
    cancelBtn.addEventListener('click', function() {
        overlay.classList.add('hidden');
        activeCard = null;
    });
    overlay.addEventListener('keydown', function(e) {
        // On a button (Cancel, Reset to defaults), Enter presses that button.
        if (e.key === 'Enter' && e.target.tagName !== 'BUTTON') commit();
    });
})();

// ── Structure settings tab ────────────────────────────────────────────────────
function updateDateSample() {
    var fmt = document.getElementById('s-date-format').value || '%Y-%m-%d';
    document.getElementById('s-date-sample').textContent = 'Sample: ' + formatStrftime(fmt);
}

function addStructValueRow(container, val) {
    var row = document.createElement('div');
    row.className = 'struct-value-row';
    var input = document.createElement('input');
    input.type = 'text';
    input.className = 'struct-value-input';
    input.value = val || '';
    var rm = document.createElement('button');
    rm.className = 'icon-btn icon-btn-danger';
    rm.type = 'button';
    rm.title = 'Remove';
    rm.innerHTML = '<svg width="14" height="14"><use href="#ico-close"/></svg>';
    rm.addEventListener('click', function() { row.remove(); });
    row.appendChild(input);
    row.appendChild(rm);
    container.appendChild(row);
    return input;
}

function addStructPresetRow(container, preset) {
    var row = document.createElement('div');
    row.className = 'struct-preset-row';
    var nameInput = document.createElement('input');
    nameInput.type = 'text';
    nameInput.className = 'struct-preset-name';
    nameInput.placeholder = 'name';
    nameInput.value = (preset && preset.name) || '';
    var tmplInput = document.createElement('input');
    tmplInput.type = 'text';
    tmplInput.className = 'struct-preset-tmpl';
    tmplInput.placeholder = 'template, e.g. IMAGE/%date/%camera';
    tmplInput.spellcheck = false;
    tmplInput.value = (preset && preset.template) || '';
    var rm = document.createElement('button');
    rm.className = 'icon-btn icon-btn-danger';
    rm.type = 'button';
    rm.title = 'Remove';
    rm.innerHTML = '<svg width="14" height="14"><use href="#ico-close"/></svg>';
    rm.addEventListener('click', function() { row.remove(); });
    row.appendChild(nameInput);
    row.appendChild(tmplInput);
    row.appendChild(rm);
    container.appendChild(row);
}

function populateStructureFields() {
    if (!currentSettings) return;
    showStructureFields({
        date_format: currentSettings.folder_var_date_format || '%Y-%m-%d',
        shoot_day:   currentSettings.folder_shoot_day || '',
        variables:   currentSettings.folder_variables || [],
        presets:     currentSettings.folder_presets || [],
    });
}

function showStructureFields(f) {
    document.getElementById('s-date-format').value = f.date_format;
    document.getElementById('s-shoot-day').value   = f.shoot_day;
    updateDateSample();
    var fvarList = document.getElementById('s-fvar-list');
    fvarList.innerHTML = '';
    f.variables.forEach(function(fv) { addFolderVarCard(fvarList, fv); });
    var presetList = document.getElementById('s-preset-list');
    presetList.innerHTML = '';
    f.presets.forEach(function(p) { addStructPresetRow(presetList, p); });
}

// What the tab shows, unfinished rows included (for undo).
function readStructureFields() {
    return {
        date_format: document.getElementById('s-date-format').value,
        shoot_day:   document.getElementById('s-shoot-day').value,
        variables: Array.from(document.querySelectorAll('#s-fvar-list .folder-var-card')).map(function(card) {
            return {
                name:   card.querySelector('.fvar-name').value,
                values: Array.from(card.querySelectorAll('.struct-value-input')).map(function(i) { return i.value; }),
            };
        }),
        presets: Array.from(document.querySelectorAll('#s-preset-list .struct-preset-row')).map(function(row) {
            return {
                name:     row.querySelector('.struct-preset-name').value,
                template: row.querySelector('.struct-preset-tmpl').value,
            };
        }),
    };
}

function structureFieldsChanged(e) { structureHistory.record(typingKey(e)); }

function addFolderVarCard(container, fvar) {
    var card = document.createElement('div');
    card.className = 'card modal-card folder-var-card';

    var header = document.createElement('div');
    header.className = 'folder-var-card-header';

    var prefix = document.createElement('span');
    prefix.className = 'folder-var-prefix';
    prefix.textContent = '%';

    var nameInp = document.createElement('input');
    nameInp.type = 'text';
    nameInp.className = 'modal-input fvar-name';
    nameInp.placeholder = 'variable name (e.g. cam, type, reel)';
    nameInp.spellcheck = false;
    nameInp.value = (fvar && fvar.name) || '';

    var rmCard = document.createElement('button');
    rmCard.className = 'icon-btn icon-btn-danger';
    rmCard.type = 'button';
    rmCard.title = 'Remove variable';
    rmCard.innerHTML = '<svg width="14" height="14"><use href="#ico-close"/></svg>';
    rmCard.addEventListener('click', function() { card.remove(); });

    header.appendChild(prefix);
    header.appendChild(nameInp);
    header.appendChild(rmCard);
    card.appendChild(header);

    var valList = document.createElement('div');
    valList.className = 'struct-value-list folder-var-values';
    ((fvar && fvar.values) || []).forEach(function(v) { addStructValueRow(valList, v); });
    card.appendChild(valList);

    var addValBtn = document.createElement('button');
    addValBtn.className = 'flat-btn';
    addValBtn.type = 'button';
    addValBtn.textContent = '+ Add value';
    addValBtn.addEventListener('click', function() { addStructValueRow(valList, '').focus(); });
    card.appendChild(addValBtn);

    container.appendChild(card);
    return nameInp;
}

function collectFolderVars() {
    var vars = [];
    document.querySelectorAll('#s-fvar-list .folder-var-card').forEach(function(card) {
        var name = card.querySelector('.fvar-name').value.trim();
        if (!name) return;
        var values = [];
        card.querySelectorAll('.struct-value-input').forEach(function(inp) {
            var v = inp.value.trim();
            if (v) values.push(v);
        });
        vars.push({ name: name, values: values });
    });
    return vars;
}

function collectStructPresets() {
    var presets = [];
    document.querySelectorAll('#s-preset-list .struct-preset-row').forEach(function(row) {
        var name = row.querySelector('.struct-preset-name').value.trim();
        var tmpl = row.querySelector('.struct-preset-tmpl').value.trim();
        if (name) presets.push({ name: name, template: tmpl });
    });
    return presets;
}

(function() {
    var dateFmt = document.getElementById('s-date-format');
    if (dateFmt) dateFmt.addEventListener('input', updateDateSample);

    var fvarAdd = document.getElementById('s-fvar-add');
    if (fvarAdd) fvarAdd.addEventListener('click', function() {
        addFolderVarCard(document.getElementById('s-fvar-list'), null).focus();
    });

    var presetAdd = document.getElementById('s-preset-add');
    if (presetAdd) presetAdd.addEventListener('click', function() {
        addStructPresetRow(document.getElementById('s-preset-list'), null);
    });

    // Typing, and the add / remove buttons (their own handlers run first).
    var panel = document.getElementById('stab-structure');
    panel.addEventListener('input', structureFieldsChanged);
    panel.addEventListener('click', function() { structureFieldsChanged(); });
})();

// ── Live structure preview tab ────────────────────────────────────────────────
var PREVIEW_STATUS = {
    will_create: { cls: 'st-create',     text: 'will be created' },
    empty:       { cls: 'st-empty',      text: 'exists — empty' },
    non_empty:   { cls: 'st-nonempty',   text: 'exists — NOT empty' },
    not_mounted: { cls: 'st-notmounted', text: 'volume not mounted' }
};

var previewTimer = null;
function refreshPreviewSoon() {
    clearTimeout(previewTimer);
    previewTimer = setTimeout(function() {
        var body = document.getElementById('sbody-preview');
        if (body && !body.classList.contains('hidden')) refreshPreview();
    }, 350);
}

async function refreshPreview() {
    var container = document.getElementById('preview-content');
    if (!container) return;
    var jobs = getJobs();
    if (!jobs.length) {
        container.innerHTML = '<div class="preview-empty-msg">No jobs.</div>';
        return;
    }

    var rows = [];
    jobs.forEach(function(job, ji) {
        var res = resolveTemplate(job);
        job.dsts.forEach(function(root) {
            var full = res.path ? joinPath(root, res.path) : root;
            if (job.copyAsSubfolder && job.src) full = joinPath(full, baseName(job.src));
            rows.push({ jobIdx: ji, root: root, full: full, res: res });
        });
    });
    if (!rows.length) {
        container.innerHTML = '<div class="preview-empty-msg">No destinations set.</div>';
        return;
    }

    var statuses;
    try {
        statuses = await invoke('dest_path_status', {
            items: rows.map(function(r) { return { root: r.root, full: r.full }; })
        });
    } catch(e) {
        statuses = rows.map(function() { return 'will_create'; });
    }
    rows.forEach(function(r, i) { r.status = statuses[i] || 'will_create'; });

    var multi = jobs.length > 1;
    container.innerHTML = '';
    jobs.forEach(function(job, ji) {
        var section = document.createElement('div');
        section.className = 'preview-job';
        var title = document.createElement('div');
        title.className = 'preview-job-title';
        title.textContent = job.name || (multi ? 'Job ' + (ji + 1) : 'Job');
        section.appendChild(title);

        var jobRows = rows.filter(function(r) { return r.jobIdx === ji; });
        if (!jobRows.length) {
            var none = document.createElement('div');
            none.className = 'preview-empty-msg';
            none.textContent = 'No destinations.';
            section.appendChild(none);
        }
        jobRows.forEach(function(r) {
            var row = document.createElement('div');
            row.className = 'preview-dest';
            var pathEl = document.createElement('div');
            pathEl.className = 'preview-path';
            var shown = shortenPath(r.full);
            if (r.res.bad && r.res.bad.length) pathEl.innerHTML = highlightBad(shown, r.res.bad);
            else pathEl.textContent = shown;
            var st = PREVIEW_STATUS[r.status] || PREVIEW_STATUS.will_create;
            var statusEl = document.createElement('div');
            statusEl.className = 'preview-status ' + st.cls;
            statusEl.textContent = st.text;
            row.appendChild(pathEl);
            row.appendChild(statusEl);
            section.appendChild(row);
        });
        container.appendChild(section);
    });
}

(function() {
    var refreshBtn = document.getElementById('preview-refresh');
    if (refreshBtn) refreshBtn.addEventListener('click', refreshPreview);
})();

// ── Update check ──────────────────────────────────────────────────────────────
// At startup (Settings → About → "Check for updates at startup") and on
// "Check now", Rust asks GitHub for the latest published release. A newer one
// shows a banner with a link to its page; nothing is downloaded. The banner
// waits for the end of a running copy.

var pendingUpdate = null;   // { version, url } of a newer release, not yet shown

function showUpdateBanner() {
    if (!pendingUpdate || copyInProgress) return;
    document.getElementById('update-text').textContent =
        'Bartleby ' + pendingUpdate.version + (pendingUpdate.prerelease ? ' (pre-release)' : '')
        + ' is available on GitHub.';
    document.getElementById('update-banner').classList.remove('hidden');
}

function hideUpdateBanner() {
    pendingUpdate = null;
    document.getElementById('update-banner').classList.add('hidden');
}

// manual: "Check now" — shows the result in the About tab, and shows the
// banner even for a version the user skipped.
async function checkForUpdate(manual) {
    var status = document.getElementById('update-check-status');
    if (manual) status.textContent = 'Checking…';
    try {
        var info = await invoke('check_for_update');
        if (!info) {
            if (manual) status.textContent = 'Bartleby is up to date.';
            return;
        }
        if (manual) status.textContent = 'Version ' + info.version + ' is available.';
        if (!manual && info.version === currentSettings.update_skipped) return;
        pendingUpdate = info;
        showUpdateBanner();
    } catch (e) {
        // Offline on set is normal: silent at startup.
        if (manual) status.textContent = 'Could not reach GitHub (' + e + ').';
    }
}

document.getElementById('update-download').addEventListener('click', function() {
    if (pendingUpdate) invoke('open_path', { path: pendingUpdate.url }).catch(function(e) {
        console.error('open_path:', e);
    });
});
document.getElementById('update-skip').addEventListener('click', function() {
    if (!pendingUpdate) return;
    currentSettings.update_skipped = pendingUpdate.version;
    persistSettings();
    hideUpdateBanner();
});
document.getElementById('update-close').addEventListener('click', hideUpdateBanner);
document.getElementById('update-check-now').addEventListener('click', function() {
    checkForUpdate(true);
});

// ── Initialisation ────────────────────────────────────────────────────────────

document.addEventListener('DOMContentLoaded', async function() {
    try { homeDir = await invoke('get_home_dir'); } catch(e) {}
    invoke('get_app_version').then(function(v) {
        var el = document.getElementById('about-version');
        if (el) el.textContent = v;
    }).catch(function() {});
    await loadSettings();
    addJob(); // first (empty) job card
    await initProjects();
    // A few seconds later, so the request never competes with startup.
    if (currentSettings && currentSettings.check_updates !== false) {
        setTimeout(function() { checkForUpdate(false); }, 3000);
    }
});
