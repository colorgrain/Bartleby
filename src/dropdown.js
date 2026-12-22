/*
  dropdown.js — drop-down lists drawn by Bartleby
  ══════════════════════════════════════════════════════════════════════════════
  WebKitGTK opens a <select> as a native GTK menu: it ignores the page's CSS
  and follows the GTK theme (dark list on a light Bartleby, and so on). Every
  <select> stays in the page as the source of truth (value, options, 'change'
  listeners, rvOptions… untouched); only its list is replaced: a click (or
  Enter / Space / Alt+Down) opens .dd-menu, built from the select's options at
  that moment, and a choice sets select.value and fires 'input' + 'change'.
  The closed control is styled in style.css (appearance: none + drawn arrow).
*/
(function() {
    'use strict';

    var menu = null;      // the open .dd-menu, or null
    var owner = null;     // the <select> it belongs to
    var active = -1;      // index (in items) of the highlighted entry
    var items = [];       // [{ el, option }] — choosable entries only

    function usable(sel) {
        return sel && sel.tagName === 'SELECT' && !sel.multiple && !(sel.size > 1);
    }

    function close(refocus) {
        if (!menu) return;
        menu.remove();
        menu = null;
        var s = owner;
        owner = null;
        items = [];
        active = -1;
        if (refocus && s) s.focus();
    }

    function highlight(i) {
        if (active >= 0 && items[active]) items[active].el.classList.remove('dd-active');
        active = i;
        if (active >= 0 && items[active]) {
            items[active].el.classList.add('dd-active');
            items[active].el.scrollIntoView({ block: 'nearest' });
        }
    }

    function choose(i) {
        var s = owner;
        var it = items[i];
        close(true);
        if (!s || !it) return;
        if (s.value !== it.option.value || s.selectedIndex !== it.option.index) {
            s.selectedIndex = it.option.index;
            s.dispatchEvent(new Event('input', { bubbles: true }));
            s.dispatchEvent(new Event('change', { bubbles: true }));
        }
    }

    function addOption(opt) {
        var el = document.createElement('div');
        el.className = 'dd-item';
        el.textContent = opt.label || opt.text;
        if (opt.title) el.title = opt.title;
        if (opt.disabled) {
            el.classList.add('dd-disabled');
        } else {
            var i = items.length;
            items.push({ el: el, option: opt });
            el.addEventListener('mousemove', function() { if (active !== i) highlight(i); });
            el.addEventListener('click', function(e) { e.stopPropagation(); choose(i); });
        }
        if (opt.selected) el.classList.add('dd-selected');
        menu.appendChild(el);
    }

    function open(sel) {
        close(false);
        if (!sel.options.length) return;
        owner = sel;
        menu = document.createElement('div');
        menu.className = 'dd-menu';
        menu.setAttribute('role', 'listbox');
        menu.addEventListener('mousedown', function(e) { e.preventDefault(); });

        Array.prototype.forEach.call(sel.children, function(child) {
            if (child.tagName === 'OPTGROUP') {
                var g = document.createElement('div');
                g.className = 'dd-group';
                g.textContent = child.label;
                menu.appendChild(g);
                Array.prototype.forEach.call(child.children, function(o) {
                    if (o.tagName === 'OPTION') addOption(o);
                });
            } else if (child.tagName === 'OPTION' && !child.hidden) {
                addOption(child);
            }
        });

        // Same font size as the control (zoom and per-field sizes follow).
        menu.style.fontSize = getComputedStyle(sel).fontSize;
        document.body.appendChild(menu);

        // Below the control, at least as wide; above it when there is no room.
        var r = sel.getBoundingClientRect();
        var vw = window.innerWidth, vh = window.innerHeight, margin = 8;
        menu.style.minWidth = r.width + 'px';
        var below = vh - r.bottom - margin, above = r.top - margin;
        var h = menu.offsetHeight;
        var up = h > below && above > below;
        menu.style.maxHeight = Math.max(120, (up ? above : below) - 4) + 'px';
        h = menu.offsetHeight;
        var w = menu.offsetWidth;
        menu.style.left = Math.max(margin, Math.min(r.left, vw - w - margin)) + 'px';
        menu.style.top = (up ? r.top - h - 4 : r.bottom + 4) + 'px';

        var cur = -1;
        items.forEach(function(it, i) { if (it.option.index === sel.selectedIndex) cur = i; });
        highlight(cur >= 0 ? cur : (items.length ? 0 : -1));
    }

    // A click on a select opens our list instead of GTK's.
    document.addEventListener('mousedown', function(e) {
        var sel = e.target.closest ? e.target.closest('select') : null;
        if (menu && !menu.contains(e.target)) {
            var wasOwner = sel && sel === owner;
            close(false);
            if (wasOwner) { e.preventDefault(); sel.focus(); return; }
        }
        if (!usable(sel) || e.button !== 0) return;
        e.preventDefault();
        if (sel.disabled) return;
        sel.focus();
        open(sel);
    }, true);

    document.addEventListener('keydown', function(e) {
        if (menu) {
            var n = items.length;
            if (e.key === 'Escape' || e.key === 'Tab') {
                close(e.key === 'Escape');
                if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); }
            } else if (e.key === 'ArrowDown') {
                highlight(n ? Math.min(n - 1, active + 1) : -1);
            } else if (e.key === 'ArrowUp') {
                highlight(n ? Math.max(0, active - 1) : -1);
            } else if (e.key === 'Home') {
                highlight(n ? 0 : -1);
            } else if (e.key === 'End') {
                highlight(n - 1);
            } else if (e.key === 'Enter' || e.key === ' ') {
                if (active >= 0) choose(active); else close(true);
            } else if (e.key.length === 1) {
                // Type-ahead: next entry starting with the letter.
                var k = e.key.toLowerCase();
                for (var j = 1; j <= n; j++) {
                    var idx = (active + j) % n;
                    if (items[idx].el.textContent.trim().toLowerCase().indexOf(k) === 0) { highlight(idx); break; }
                }
            } else {
                return;
            }
            e.preventDefault();
            e.stopPropagation();
            return;
        }
        var sel = document.activeElement;
        if (!usable(sel) || sel.disabled) return;
        if (e.key === 'Enter' || e.key === ' ' || (e.altKey && (e.key === 'ArrowDown' || e.key === 'ArrowUp')) || e.key === 'F4') {
            e.preventDefault();
            e.stopPropagation();
            open(sel);
        }
    }, true);

    // Anything that moves the control closes the list.
    window.addEventListener('resize', function() { close(false); });
    window.addEventListener('blur', function() { close(false); });
    document.addEventListener('scroll', function(e) {
        if (menu && !menu.contains(e.target)) close(false);
    }, true);
})();
