// Agent tile grid: where each open chat's tile sits (state `tile_slots`: {chat id: cell index}).
// Open chats without a cell take the lowest free cells, in `.chats` order (the same rule the grid's jq
// uses, so both agree). Action `tiles.move {dragged, to}` puts a tile in cell `to`; a tile already there
// swaps into the dragged tile's old cell.
//
// Tabs (in the title bar): each has its own grid and cells. state `tile_tabs` [{id, name, fixed}],
// `tab_cur`, `tile_tab` {tile: tab}, `tab_slots` {tab: {tile: cell}}, `tab_sel` {tab: selected tile},
// `tab_thumb` {tab: scroll}. `tile_slots` always holds the current tab's cells only, so everything that
// reads the highest occupied cell (grid height, scrolling, `off`) counts the current tab alone.
// Keys: ctrl-cmd-arrows select a tile, alt-cmd-arrows swap it with its neighbour (down can open one new row).

use std::collections::BTreeMap;

fn project_folder(repo: &str) -> String {
    let ctx = ab::context();
    let daemon = &ctx["settings"]["daemon"];
    let local = &daemon["local_projects"];
    if local.is_object() {
        return local[repo]["primary"].as_str().or_else(|| local["turtwig"]["primary"].as_str())
            .unwrap_or("~/dev/turtwig").to_owned();
    }
    daemon["repos"][repo]["primary"].as_str()
        .map(str::to_owned).unwrap_or_else(|| format!("~/code/{repo}"))
}

fn term_tiles() -> Vec<Value> {
    ab::context()["state"]["term_tiles"].as_array().cloned().unwrap_or_default()
}

fn assignment() -> BTreeMap<String, i64> {
    let ctx = ab::context();
    // Same item order as the grid's jq: open chats, then terminal tiles ("term:ID").
    let mut open: Vec<String> = ctx["chats"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|c| c["open"].as_bool().unwrap_or(false))
                .filter_map(|c| c["id"].as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    for t in term_tiles() {
        if let Some(id) = t["id"].as_str() {
            open.push(format!("term:{id}"));
        }
    }
    // The designer is a tile too while it's open (state.designer_open).
    if ctx["state"]["designer_open"].as_bool() == Some(true) {
        open.push("term:designer".to_string());
    }
    // Only the current tab's tiles; a tile with no tab yet joins the current one (new tiles open there).
    let cur = cur_tab();
    let tt = ctx["state"]["tile_tab"].clone();
    let mut claim = vec![];
    open.retain(|id| match tt[id.as_str()].as_str() {
        Some(t) => t == cur,
        None => {
            claim.push(id.clone());
            true
        }
    });
    if !claim.is_empty() {
        let mut tt = obj(&tt);
        for id in claim {
            tt[id.as_str()] = json!(cur);
        }
        ab::set("tile_tab", tt);
    }
    let saved = {
        let ts = &ctx["state"]["tab_slots"][cur.as_str()];
        if ts.is_object() { ts.clone() } else { ctx["state"]["tile_slots"].clone() }
    };
    if ctx["browser"]["detached"] == true { open.retain(|id| id != "term:browser"); }
    layout_for(&ctx,&cur,&open,&saved,grid_cols(main_w(&ctx)))
}

// A cell number only makes sense for a particular column count. Keep the last
// positions per width and tab. Popping the browser out frees its cells, and
// docking it restores the pre-detach layout, including intentional gaps.
fn grid_key(ctx: &Value, cols: i64) -> String {
    let detached = ctx["browser"]["detached"] == true &&
        ctx["state"]["tile_tab"]["term:browser"].as_str().unwrap_or("work") == ctx["state"]["tab_cur"].as_str().unwrap_or("work");
    if detached { format!("{cols}-out") } else { cols.to_string() }
}

fn pack(open: &[String], old: &BTreeMap<String, i64>, preferred: &BTreeMap<String, i64>,
        sp: &BTreeMap<String, (i64,i64)>, cols: i64) -> BTreeMap<String, i64> {
    let mut order = open.to_vec();
    order.sort_by_key(|id| (preferred.get(id).is_none(), preferred.get(id).or(old.get(id)).copied().unwrap_or(i64::MAX)));
    let mut occupied = std::collections::BTreeSet::new();
    let mut result = BTreeMap::new();
    for id in order {
        let (w,h) = sp.get(&id).copied().unwrap_or((1,1));
        let w = w.min(cols);
        let fits = |a:i64| a >= 0 && a % cols + w <= cols &&
            (0..h).all(|r| (0..w).all(|c| !occupied.contains(&(a+r*cols+c))));
        let slot = preferred.get(&id).copied().filter(|a| fits(*a))
            .unwrap_or_else(|| (0..).find(|a| fits(*a)).unwrap());
        occupied.extend(block(slot,w,h,cols));
        result.insert(id,slot);
    }
    result
}

fn layout_for(ctx: &Value, tab: &str, open: &[String], saved: &Value, cols: i64) -> BTreeMap<String,i64> {
    let old = to_map(saved);
    let sp = spans();
    let key = grid_key(ctx,cols);
    let layouts = &ctx["state"]["tile_layouts"][tab];
    if layouts["current"].as_str()==Some(&key) {
        return pack(open,&old,&old,&sp,cols);
    }
    // Pre-profile layouts don't say which display they came from. If the
    // current grid cannot fit them, remember the first wider one that can.
    let prior = layouts["current"].as_str().map(str::to_owned).unwrap_or_else(|| {
        let ids:Vec<_> = old.keys().cloned().collect();
        (cols..=6).find(|n| pack(&ids,&old,&old,&sp,*n)==old).unwrap_or(cols).to_string()
    });
    let preferred = if prior == key { old.clone() } else { to_map(&layouts[key.as_str()]) };
    let m = pack(open,&old,&preferred,&sp,cols);
    let mut all = obj(&ctx["state"]["tile_layouts"]);
    if prior != key { all[tab][prior.as_str()] = saved.clone(); }
    all[tab]["current"] = json!(key);
    ab::set("tile_layouts",all);
    m
}

// ---- Spans (bento tiles): state `tile_spans` {tile id: {w, h}}, in grid cells; a tile's slot is its
// top-left cell. ⌃⌘⇧ arrows grow the selected tile toward that side, ⌃⌥⌘⇧ arrows shrink that side (tiles.span). ----

// The tile area's width. The layout isn't always in a script's context (it was missing when a new chat
// arrived, so the grid was taken for 2 columns and the chat landed under a spanning tile): the last
// width seen is kept in state.tile_w and used then.
fn main_w(ctx: &Value) -> f64 {
    match ctx["app"]["layout"]["main-area"]["w"].as_f64() {
        Some(w) if w > 0.0 => {
            if ctx["state"]["tile_w"].as_f64() != Some(w) {
                ab::set("tile_w", json!(w));
            }
            w
        }
        _ => ctx["app"]["window"]["width"].as_f64().filter(|w| *w > 0.0).or_else(||ctx["state"]["tile_w"].as_f64()).unwrap_or(1200.0),
    }
}

fn spans() -> BTreeMap<String, (i64, i64)> {
    let mut out = BTreeMap::new();
    if let Some(o) = ab::context()["state"]["tile_spans"].as_object() {
        for (k, v) in o {
            let w = v["w"].as_i64().unwrap_or(1).max(1);
            let h = v["h"].as_i64().unwrap_or(1).max(1);
            if w > 1 || h > 1 {
                out.insert(k.clone(), (w, h));
            }
        }
    }
    out
}

// A tile's size at `slot`, its width cut to the columns left in its row (as the grid's jq does).
fn size_at(sp: &BTreeMap<String, (i64, i64)>, id: &str, slot: i64, cols: i64) -> (i64, i64) {
    let (w, h) = sp.get(id).copied().unwrap_or((1, 1));
    (w.min(cols - slot % cols).max(1), h)
}

fn block(slot: i64, w: i64, h: i64, cols: i64) -> Vec<i64> {
    (0..h).flat_map(|r| (0..w).map(move |c| slot + r * cols + c)).collect()
}

// Every cell a tile covers, to the tile's id.
fn cover(m: &BTreeMap<String, i64>, cols: i64) -> BTreeMap<i64, String> {
    let sp = spans();
    let mut out = BTreeMap::new();
    for (id, slot) in m {
        let (w, h) = size_at(&sp, id, *slot, cols);
        for c in block(*slot, w, h, cols) {
            out.entry(c).or_insert_with(|| id.clone());
        }
    }
    out
}

// Puts tile `id` (size w×h) at `to`. Tiles it now overlaps move: a 1×1 tile into a cell `id` left (so a
// one-step move is a swap), anything else to the first place it fits.
fn place(m: &mut BTreeMap<String, i64>, id: &str, to: i64, w: i64, h: i64, cols: i64) {
    let sp = spans();
    let old: Vec<i64> = m.get(id).map(|s| { let (ow, oh) = size_at(&sp, id, *s, cols); block(*s, ow, oh, cols) }).unwrap_or_default();
    let new = block(to, w, h, cols);
    m.insert(id.to_string(), to);
    let mut displaced: Vec<String> = vec![];
    for (other, slot) in m.iter() {
        if other == id {
            continue;
        }
        let (ow, oh) = size_at(&sp, other, *slot, cols);
        if block(*slot, ow, oh, cols).iter().any(|c| new.contains(c)) {
            displaced.push(other.clone());
        }
    }
    for d in &displaced {
        m.remove(d);
    }
    let mut vacated: Vec<i64> = old.into_iter().filter(|c| !new.contains(c)).collect();
    vacated.sort();
    for d in displaced {
        let taken = cover(m, cols);
        let (dw, dh) = sp.get(&d).copied().unwrap_or((1, 1));
        let fits = |a: i64| a % cols + dw.min(cols) <= cols && block(a, dw.min(cols), dh, cols).iter().all(|c| !taken.contains_key(c));
        let spot = if dw == 1 && dh == 1 { vacated.iter().copied().find(|c| fits(*c)) } else { None };
        let spot = spot.unwrap_or_else(|| (0..).find(|a| fits(*a)).unwrap());
        m.insert(d, spot);
    }
}

// ---- Closing a tile closes its gap: the tiles after it (reading order) slide back to fill it, so the
// free cell (the New tile box) ends up after the last tile. Tiles before the closed one stay put. ----

// Whether `id` no longer has a tile on `tab`: closed, or moved to another tab.
fn gone(ctx: &Value, id: &str, tab: &str) -> bool {
    let st = &ctx["state"];
    if let Some(t) = st["tile_tab"][id].as_str() {
        if t != tab {
            return true;
        }
    }
    if id == "term:designer" {
        return st["designer_open"].as_bool() != Some(true);
    }
    if let Some(t) = id.strip_prefix("term:") {
        return !term_tiles().iter().any(|x| x["id"].as_str() == Some(t));
    }
    let chats = ctx["chats"].as_array().cloned().unwrap_or_default();
    // No chat list yet (starting, reconnecting): say nothing is gone rather than collapse the grid.
    if chats.is_empty() {
        return false;
    }
    chats.iter().find(|c| c["id"].as_str() == Some(id)).map_or(true, |c| c["open"].as_bool() != Some(true))
}

// `slots` without the tiles in `removed`, the later tiles packed back in order from the first freed cell.
fn compacted(slots: &BTreeMap<String, i64>, removed: &[String], cols: i64) -> BTreeMap<String, i64> {
    let first = removed.iter().filter_map(|id| slots.get(id)).copied().min().unwrap_or(0);
    let sp = spans();
    let mut m: BTreeMap<String, i64> = slots.iter().filter(|(k, v)| !removed.contains(k) && **v < first).map(|(k, v)| (k.clone(), *v)).collect();
    let mut later: Vec<(i64, String)> = slots.iter().filter(|(k, v)| !removed.contains(k) && **v >= first).map(|(k, v)| (*v, k.clone())).collect();
    later.sort();
    for (_, id) in later {
        let (w, h) = sp.get(&id).copied().unwrap_or((1, 1));
        let w = w.min(cols).max(1);
        let taken = cover(&m, cols);
        let spot = (first..).find(|a| a % cols + w <= cols && block(*a, w, h, cols).iter().all(|c| !taken.contains_key(c))).unwrap();
        m.insert(id, spot);
    }
    m
}

fn to_map(v: &Value) -> BTreeMap<String, i64> {
    v.as_object().map(|o| o.iter().filter_map(|(k, v)| v.as_i64().map(|i| (k.clone(), i))).collect()).unwrap_or_default()
}

fn to_value(m: &BTreeMap<String, i64>) -> Value {
    let mut o = json!({});
    for (k, v) in m {
        o[k.as_str()] = json!(v);
    }
    o
}

fn seen(tab: &str, m: &BTreeMap<String, i64>) {
    let mut all = obj(&ab::context()["data"]["tile_seen"]);
    if all[tab] == to_value(m) {
        return;
    }
    all[tab] = to_value(m);
    ab::data("tile_seen", all);
}

// Keep the last chat record while its reserved cell waits for the normal close debounce. Provider
// handoffs can briefly omit a chat from the model; the tile must not become the New tile box then.
fn preserve_transient_chats() {
    let ctx = ab::context();
    let mut reserved = std::collections::HashSet::new();
    for slots in ctx["state"]["tab_slots"].as_object().into_iter().flat_map(|m| m.values()) {
        if let Some(m) = slots.as_object() { reserved.extend(m.keys().cloned()); }
    }
    if let Some(m) = ctx["state"]["tile_slots"].as_object() { reserved.extend(m.keys().cloned()); }
    let mut cache = obj(&ctx["data"]["tile_transient_chats"]);
    if let Some(m) = cache.as_object_mut() {
        m.retain(|id, _| reserved.contains(id));
        for c in ctx["chats"].as_array().into_iter().flatten() {
            if let Some(id) = c["id"].as_str() {
                if c["open"].as_bool() == Some(true) && reserved.contains(id) {
                    m.entry(id.to_string()).or_insert_with(|| c.clone());
                }
            }
        }
    }
    if ctx["data"]["tile_transient_chats"] != cache { ab::data("tile_transient_chats", cache); }
}

// An explicit close is authoritative for just that id, even offline. Only
// inferred disappearances need the reconnect, drag and two-second safeguards.
fn compact_closed(explicit: Option<&str>) {
    let ctx = ab::context();
    let st = &ctx["state"];
    if let Some(id) = explicit {
        // A reopen in the same batch wins. A model handoff may have already
        // given the cell to a replacement, so never infer its old position here.
        if ctx["chats"].as_array().into_iter().flatten().any(|c| c["id"] == id && c["open"] == true) {
            return;
        }
        let mut cache = obj(&ctx["data"]["tile_transient_chats"]);
        if cache.as_object_mut().and_then(|m| m.remove(id)).is_some() {
            ab::data("tile_transient_chats", cache);
        }
    } else if ctx["app"]["drag"]["kind"] == "tile" || ctx["app"]["connected"] != true {
        return;
    }
    let cols = grid_cols(main_w(&ctx));
    let cur = cur_tab();
    let mut ts = obj(&st["tab_slots"]);
    let mut changed = false;
    let mut tab_ids: Vec<String> = ts.as_object().map(|o| o.keys().cloned().collect()).unwrap_or_default();
    if !tab_ids.contains(&cur) {
        tab_ids.push(cur.clone());
    }
    for tab in tab_ids {
        // The current tab's live cells are tile_slots.
        let mut slots = to_map(if tab == cur { &st["tile_slots"] } else { &ts[tab.as_str()] });
        let removed = if let Some(id) = explicit {
            if !slots.contains_key(id) {
                continue;
            }
            vec![id.to_owned()]
        } else {
            // Close actions (notes, Slack, redo chats) drop their tile from tile_slots themselves: compare with
            // the cells last seen here (data.tile_seen) to know where it was.
            if tab == cur {
                for (id, cell) in to_map(&ctx["data"]["tile_seen"][tab.as_str()]) {
                    if !slots.contains_key(&id) && gone(&ctx, &id, &tab) {
                        slots.insert(id, cell);
                    }
                }
            }
            // A tile counts as closed only after it has been gone for 2 seconds running (a chat can blink out
            // of the list while the daemon restarts or a chat is being replaced).
            let now = ctx["now"].as_f64().unwrap_or(0.0);
            let mut first_gone = obj(&ctx["data"]["tile_gone"][tab.as_str()]);
            let gone_now: Vec<String> = slots.keys().filter(|id| gone(&ctx, id, &tab)).cloned().collect();
            let before = first_gone.clone();
            if let Some(o) = first_gone.as_object_mut() {
                o.retain(|k, _| gone_now.contains(k));
                for id in &gone_now {
                    o.entry(id.clone()).or_insert(json!(now));
                }
            }
            let removed: Vec<String> = gone_now.iter().filter(|id| now - first_gone[id.as_str()].as_f64().unwrap_or(now) >= 2.0).cloned().collect();
            if first_gone != before {
                let mut all = obj(&ctx["data"]["tile_gone"]);
                all[tab.as_str()] = first_gone;
                ab::data("tile_gone", all);
            }
            removed
        };
        if removed.is_empty() {
            if tab == cur {
                seen(&tab, &slots);
            }
            continue;
        }
        let m = compacted(&slots, &removed, cols);
        // The selected tile closed: the tile right before it (in grid order) is selected and takes typing; the
        // first tile when it was the first. Tiles before it haven't moved, so the cells say which that is.
        if tab == cur {
            let sel = st["tab_sel"][tab.as_str()].as_str().map(str::to_string);
            if let Some(closed) = sel.filter(|s| removed.contains(s)) {
                let at = slots.get(&closed).copied().unwrap_or(0);
                let before = m.iter().filter(|(_, c)| **c < at).max_by_key(|(_, c)| **c).map(|(id, _)| id.clone());
                let next = before.or_else(|| m.iter().min_by_key(|(_, c)| **c).map(|(id, _)| id.clone()));
                let id = next.as_deref().unwrap_or("cell:0");
                set_selected(id);
                focus_tile(id);
            }
        }
        if tab == cur {
            ab::set("tile_slots", to_value(&m));
            seen(&tab, &m);
        }
        ts[tab.as_str()] = to_value(&m);
        changed = true;
    }
    if changed {
        ab::set("tab_slots", ts);
    }
}

fn set_span(id: &str, w: i64, h: i64) {
    let mut all = obj(&ab::context()["state"]["tile_spans"]);
    if w <= 1 && h <= 1 {
        if let Some(o) = all.as_object_mut() {
            o.remove(id);
        }
    } else {
        all[id] = json!({ "w": w, "h": h });
    }
    ab::set("tile_spans", all);
}

// Each tile keeps its own title color (state `tile_color:<id>`), whatever cell it sits in. A tile
// without one gets the least-used palette color among the open tiles (ties: theme.tile_tint_order), so all are used
// before any repeats.
fn assign_colors(m: &BTreeMap<String, i64>) {
    let st = ab::context()["state"].clone();
    let n_colors = ab::context()["theme"]["tile_tints"].as_array().map(|a| a.len()).unwrap_or(8).max(1);
    let mut used = vec![0usize; n_colors];
    let mut missing: Vec<(i64, String)> = vec![];
    for (id, slot) in m {
        match st[format!("tile_color:{id}").as_str()].as_i64() {
            Some(c) => used[(c.max(0) as usize) % n_colors] += 1,
            None => missing.push((*slot, id.clone())),
        }
    }
    // In grid order, so a fresh grid reads left-to-right through theme.tile_tint_order; a new tile takes
    // the first color in that order not already on the grid (close the last tile, open one: same color).
    missing.sort();
    let mut order: Vec<usize> = ab::context()["theme"]["tile_tint_order"]
        .as_array()
        .map(|a| a.iter().filter_map(|v| v.as_u64()).map(|v| v as usize % n_colors).collect())
        .unwrap_or_default();
    for i in 0..n_colors {
        if !order.contains(&i) {
            order.push(i);
        }
    }
    for (_, id) in missing {
        let (_, c) = order.iter().enumerate().map(|(rank, c)| (rank, *c)).min_by_key(|(rank, c)| (used[*c], *rank)).unwrap();
        used[c] += 1;
        ab::set(&format!("tile_color:{id}"), json!(c));
    }
}

fn open_count() -> i64 {
    let ctx = ab::context();
    let chats = ctx["chats"].as_array().map(|a| a.iter().filter(|c| c["open"].as_bool() == Some(true)).count()).unwrap_or(0);
    let terms = ctx["state"]["term_tiles"].as_array().map(|a| a.len()).unwrap_or(0);
    (chats + terms) as i64
}

// state.tile_pending {label, at, count}: shown as a placeholder tile until a new tile appears (the
// open count grows) or 60 s pass.
fn mark_pending(label: &str) -> Value {
    let at = ab::context()["now"].clone();
    ab::set("tile_pending", json!({ "label": label, "at": at, "count": open_count() }));
    ab::set("tile_adopt", at.clone());
    at
}

// state.tile_adopt (a time): the user just asked for a new tile. The next tile to appear on this tab
// takes the selected empty cell (where the New tile box was), the selection ring and typing.
fn want_adopt() {
    ab::set("tile_adopt", ab::context()["now"].clone());
}

fn adopt_new(m: &mut BTreeMap<String, i64>) {
    let ctx = ab::context();
    let st = &ctx["state"];
    let Some(at) = st["tile_adopt"].as_f64() else { return };
    if ctx["now"].as_f64().unwrap_or(0.0) - at > 30.0 {
        ab::set("tile_adopt", Value::Null);
        return;
    }
    let cur = cur_tab();
    let saved = if st["tab_slots"][cur.as_str()].is_object() { &st["tab_slots"][cur.as_str()] } else { &st["tile_slots"] };
    let Some(id) = m.keys().filter(|id| saved[id.as_str()].is_null()).last().cloned() else { return };
    ab::set("tile_adopt", Value::Null);
    if let Some(cell) = selected().as_deref().and_then(empty_cell) {
        let cols = grid_cols(main_w(&ctx));
        let others: BTreeMap<String, i64> = m.iter().filter(|(k, _)| **k != id).map(|(k, v)| (k.clone(), *v)).collect();
        if !cover(&others, cols).contains_key(&cell) {
            m.insert(id.clone(), cell);
        }
    }
    set_selected(&id);
    focus_tile(&id);
    // A tile that landed below what shows (a full page gets a new row): the page scrolls to it, once the
    // grid has drawn its row.
    if let Some(cell) = m.get(&id).copied() {
        let (w, wh) = (main_w(&ctx), ctx["app"]["window"]["height"].as_f64().unwrap_or(1000.0));
        ab::after(300, move || scroll_to(cell, w, wh));
    }
}

fn check_pending() {
    let ctx = ab::context();
    if ctx["data"]["agent_starts"].as_object().is_some_and(|m| !m.is_empty()) { finish_agents(&ctx); }
    let p = &ctx["state"]["tile_pending"];
    if p.is_null() {
        return;
    }
    let now = ctx["now"].as_f64().unwrap_or(0.0);
    let landed = open_count() > p["count"].as_i64().unwrap_or(0);
    if landed || now - p["at"].as_f64().unwrap_or(0.0) > 60.0 {
        ab::set("tile_pending", Value::Null);
    }
}

fn save(m: &BTreeMap<String, i64>) {
    assign_colors(m);
    let mut obj = json!({});
    for (k, v) in m {
        obj[k.as_str()] = json!(v);
    }
    ab::set("tile_slots", obj.clone());
    let mut ts = self::obj(&ab::context()["state"]["tab_slots"]);
    ts[cur_tab().as_str()] = obj;
    ab::set("tab_slots", ts);
}


// model.handoff on an empty chat sets state.tile_replace {old, dir, agent, at}: the new chat on the
// other agent takes the old chat's tab, cell, selection and color, and the old (empty) chat closes.
fn take_over_replaced() {
    let ctx = ab::context();
    let r = ctx["state"]["tile_replace"].clone();
    let Some(old) = r["old"].as_str().map(|s| s.to_string()) else { return };
    if ctx["now"].as_f64().unwrap_or(0.0) - r["at"].as_f64().unwrap_or(0.0) > 60.0 {
        ab::set("tile_replace", Value::Null);
        return;
    }
    let st = &ctx["state"];
    let Some(newc) = ctx["chats"].as_array().and_then(|cs| {
        cs.iter().rev().find(|c| {
            c["open"].as_bool() == Some(true)
                && c["id"].as_str() != Some(old.as_str())
                && c["dir"] == r["dir"]
                && c["agent"] == r["agent"]
                && st["tile_tab"][c["id"].as_str().unwrap_or("")].is_null()
        })
    }).and_then(|c| c["id"].as_str().map(|s| s.to_string())) else { return };
    ab::set("tile_replace", Value::Null);
    replace_tile(old, newc);
}

fn replace_tile(old: String, newc: String) {
    let ctx = ab::context();
    let st = &ctx["state"];
    let mut spans = obj(&st["tile_spans"]);
    if let Some(span) = spans.as_object_mut().and_then(|m| m.remove(&old)) {
        spans[newc.as_str()] = span;
        ab::set("tile_spans", spans);
    }
    let tab = st["tile_tab"][old.as_str()].as_str().map(|s| s.to_string()).unwrap_or_else(cur_tab);
    let mut tt = obj(&st["tile_tab"]);
    tt[newc.as_str()] = json!(tab);
    ab::set("tile_tab", tt);
    let mut ts = obj(&st["tab_slots"]);
    // The new chat may already have been assigned a temporary slot.
    for row in ts.as_object_mut().unwrap().values_mut() {
        if let Some(m) = row.as_object_mut() { m.remove(&newc); }
    }
    let mut slots = obj(&ts[tab.as_str()]);
    if let Some(cell) = slots[old.as_str()].as_i64() {
        if let Some(o) = slots.as_object_mut() { o.remove(&old); }
        slots[newc.as_str()] = json!(cell);
    }
    ts[tab.as_str()] = slots.clone();
    ab::set("tab_slots", ts);
    if tab == cur_tab() {
        ab::set("tile_slots", slots);
    }
    let mut sel = obj(&st["tab_sel"]);
    if sel[tab.as_str()].as_str() == Some(old.as_str()) {
        sel[tab.as_str()] = json!(newc);
        ab::set("tab_sel", sel);
    }
    // No node-key alias: the new chat gets a fresh tile. Reusing the old tile's key kept its transcript and
    // composer bound to the old chat, so the new chat's replies never showed.
    ab::set("tile_key_alias", Value::Null);
    let color = st[format!("tile_color:{old}").as_str()].clone();
    if !color.is_null() {
        ab::set(&format!("tile_color:{newc}"), color);
    }
    if old == "term:designer" {
        // The designer tile hands its cell to the new chat (designer.handoff) and closes.
        ab::set("designer_open", json!(false));
        if st["focus_term"].as_str() == Some("designer") {
            ab::set("focus_term", Value::Null);
        }
    } else {
        ab::run(json!({ "do": "chat.close", "chat": old }));
    }
}

fn obj(v: &Value) -> Value {
    if v.is_object() { v.clone() } else { json!({}) }
}

fn cur_tab() -> String {
    ab::context()["state"]["tab_cur"].as_str().unwrap_or("work").to_string()
}

fn tabs() -> Vec<Value> {
    ab::context()["state"]["tile_tabs"].as_array().cloned().unwrap_or_default()
}

// First run: the four tabs, every tile already open filed under Work with its current cell.
fn ensure_tabs() {
    let st = ab::context()["state"].clone();
    if st["tile_tabs"].as_array().map_or(false, |a| !a.is_empty()) {
        return;
    }
    let t = |id: &str, name: &str| json!({ "id": id, "name": name, "fixed": true });
    ab::set("tile_tabs", json!([t("work", "Development"), t("personal", "Personal"), t("productivity", "Productivity")]));
    let slots = obj(&st["tile_slots"]);
    let mut tt = obj(&st["tile_tab"]);
    if let Some(o) = slots.as_object() {
        for k in o.keys() {
            tt[k.as_str()] = json!("work");
        }
    }
    ab::set("tile_tab", tt);
    ab::set("tab_slots", json!({ "work": slots }));
    ab::set("tab_cur", json!("work"));
}

fn grid_cols(w: f64) -> i64 {
    if w < 900.0 { 1 } else if w < 1400.0 { 2 } else if w < 2000.0 { 3 } else if w < 2300.0 { 4 } else if w < 2900.0 { 5 } else { 6 }
}

// How many cells the grid shows (same as its jq): the rows the tiles fill, at least a screenful, plus
// one more row when every cell is taken.
fn grid_cells(m: &BTreeMap<String, i64>, cols: i64, wh: f64) -> i64 {
    covered_cells(&cover(m, cols), cols, wh)
}

fn covered_cells(cov: &BTreeMap<i64, String>, cols: i64, wh: f64) -> i64 {
    let ch = (((wh - 110.0) / 2.0).floor()).max(340.0);
    let vis = ((((wh - 58.0) - 12.0) / (ch + 10.0)).floor() as i64).max(1);
    let mx = cov.keys().copied().max().unwrap_or(-1);
    let rows = ((mx + 1 + cols - 1) / cols).max(vis);
    let used = cov.len() as i64;
    (if used >= rows * cols { rows + 1 } else { rows }) * cols
}

// The cell number of a selected empty cell ("cell:N").
fn empty_cell(id: &str) -> Option<i64> {
    id.strip_prefix("cell:")?.parse().ok()
}

fn selected() -> Option<String> {
    let st = ab::context()["state"].clone();
    st["tab_sel"][cur_tab().as_str()].as_str().map(|s| s.to_string())
}

fn set_selected(id: &str) {
    let mut sel = obj(&ab::context()["state"]["tab_sel"]);
    sel[cur_tab().as_str()] = json!(id);
    ab::set("tab_sel", sel);
    // The sidebar marks an agent's finished run "Completed" until its tile has been selected (sidebar.rs).
    // The selected tile's chat is the app's selected chat too, so typing, ⌘Esc and anything else that acts
    // on "the selected chat" lands in this tile, not the one shown before.
    if !id.starts_with("term:") && !id.starts_with("cell:") {
        ab::run(json!({ "do": "chat.show", "chat": id }));
        ab::run(json!({ "do": "sidebar.seen", "id": id }));
    }
}

// Put typing in the tile's message box. Focus goes to "none" first and the tile is focused ~150 ms
// later (focusing straight from one text box to another left keys dead until the window was clicked).
// chat.show runs first: a new agent tile has no message box until it has.
fn focus_tile(id: &str) {
    let seq = ab::context()["data"]["tile_focus_seq"].as_u64().unwrap_or(0) + 1;
    ab::data("tile_focus_seq", json!(seq));
    ab::run(json!({ "do": "focus", "area": "none" }));
    // An empty cell (the New tile box) has nothing to type in.
    if id.starts_with("cell:") {
        return;
    }
    let id = id.to_string();
    let tab = cur_tab();
    ab::after(150, move || {
        if ab::context()["data"]["tile_focus_seq"].as_u64() != Some(seq) || cur_tab() != tab || selected().as_deref() != Some(id.as_str()) {
            return;
        }
        // Tiles that aren't agent chats: the designer's message box, a Redo agent's, or the shell itself.
        // Notes, Slack and Shortcuts have no one box to type in, so focus stays off.
        if let Some(t) = id.strip_prefix("term:") {
            if t == "designer" {
                ab::run(json!({ "do": "focus", "area": "composer", "chat": "designer" }));
                return;
            }
            let Some(tile) = term_tiles().into_iter().find(|x| x["id"].as_str() == Some(t)) else { return };
            match tile["kind"].as_str().unwrap_or("") {
                "redo" => ab::run(json!({ "do": "ui.focus", "id": format!("redo-input[{id}]") })),
                "notes" | "slack" | "shortcuts" => {}
                // The browser: typing goes to the page showing.
                "browser" => ab::run(json!({ "do": "browser.page", "what": "focus" })),
                _ => {
                    ab::run(json!({ "do": "terminal.select", "path": tile["cwd"].as_str().unwrap_or(""), "id": t }));
                    ab::run(json!({ "do": "terminal.focus", "path": tile["cwd"], "id": t }));
                }
            }
            return;
        }
        ab::run(json!({ "do": "chat.show", "chat": id }));
        ab::run(json!({ "do": "focus", "area": "composer", "chat": id }));
    });
}

// Scroll the tile page (the native `tile-page` scroll view) the least that shows the tile in `cell`.
fn scroll_to(cell: i64, w: f64, wh: f64) {
    let cols = grid_cols(w) as f64;
    let ch = (((wh - 110.0) / 2.0).floor()).max(340.0);
    let top = (cell as f64 / cols).floor() * (ch + 10.0);
    let ctx = ab::context();
    let rows = ctx["state"]["tile_slots"].as_object().and_then(|m|
        m.iter().find(|(_,v)| v.as_i64() == Some(cell)).and_then(|(id,_)|ctx["state"]["tile_spans"][id]["h"].as_i64())).unwrap_or(1);
    let height = ((rows as f64)*(ch+10.)+6.).min((wh - 60.).max(1.));
    ab::run(json!({ "do": "ui.scroll", "handle": "tile-page", "reveal_top": top, "reveal_height": height }));
}

thread_local! {
    // How far the tile page is scrolled, as the action switching tabs was told (scripts can't see the layout).
    static PAGE_SCROLL: std::cell::Cell<Option<f64>> = const { std::cell::Cell::new(None) };
}

// {scroll}: the page's scroll offset in points, from settings (tile-grid's top minus tile-grid-cells' top).
fn note_scroll(args: &Value) {
    let y = args["scroll"].as_f64().or(args["scroll"].as_str().and_then(|s| s.parse().ok()));
    PAGE_SCROLL.with(|p| p.set(y));
}

fn switch_tab(to: &str) {
    let cur = cur_tab();
    if to == cur || !tabs().iter().any(|t| t["id"].as_str() == Some(to)) {
        return;
    }
    ab::run(json!({ "do": "focus", "area": "none" }));
    // File the current tab's cells (and any new tile) before leaving it.
    let m = assignment();
    save(&m);
    let ctx = ab::context();
    let st = ctx["state"].clone();
    // Each tab keeps how far its page was scrolled (state.tab_scroll {tab: points}), put back when the tab
    // is shown again. The key or click that switches tabs says how far (`scroll`, see note_scroll).
    let mut scrolls = obj(&st["tab_scroll"]);
    if let Some(y) = PAGE_SCROLL.with(|p| p.take()) {
        scrolls[cur.as_str()] = json!(y.max(0.0));
        ab::set("tab_scroll", scrolls.clone());
    }
    let back = scrolls[to].as_f64().unwrap_or(0.0);
    ab::set("tab_cur", json!(to));
    ab::set("tile_slots", obj(&st["tab_slots"][to]));
    ab::run(json!({ "do": "ui.scroll", "handle": "tile-page", "to": back }));
    if back > 0.0 {
        // Again once the tab's own tiles are laid out (the page may have been too short to scroll that far).
        let tab = to.to_string();
        ab::after(80, move || {
            if cur_tab() == tab {
                ab::run(json!({ "do": "ui.scroll", "handle": "tile-page", "to": back }));
            }
        });
    }
    let m = assignment();
    save(&m);
    if let Some(id) = selected().filter(|id| m.contains_key(id)) {
        focus_tile(&id);
    }
}

// A Designer running as an agent tile has its own provider thread. Create
// an empty one in the settings folder, without importing any prior messages.
fn idle_designer(ctx: &Value, id: &str) -> bool {
    ctx["chats"].as_array().is_some_and(|cs| cs.iter().any(|c|
        c["id"] == id && c["open"] == true && c["state"] == "idle"
        && c["host"] == "mac" && c["dir"].as_str().is_some_and(|d| d.ends_with("/.agent-box/state/settings"))
        && !c["queued"].as_array().is_some_and(|a| !a.is_empty())
        && !c["attachments"].as_array().is_some_and(|a| !a.is_empty())
    )) && ctx["composers"][id].as_str().unwrap_or("").is_empty()
}

fn finish_designer(old: String, new: String, effort: Value, tries: usize) {
    let ctx = ab::context();
    let ready = ctx["chats"].as_array().is_some_and(|cs| cs.iter().any(|c|
        c["id"] == new && c["open"] == true && c["alive"] == true));
    if !ready && tries > 0 {
        ab::after(200, move || finish_designer(old, new, effort, tries - 1));
        return;
    }
    ab::data("starting_designer", false);
    if !ready || !idle_designer(&ctx, &old) || !ctx["state"]["tile_slots"][old.as_str()].is_number() {
        ab::notify("Kept the original Designer open. Check the sidebar for the new thread.");
        return;
    }
    let focus = selected().as_deref() == Some(old.as_str());
    replace_tile(old, new.clone());
    if effort.is_string() {
        ab::run(json!({"do":"model.select", "chat":new, "effort":effort}));
    }
    if focus {
        set_selected(&new);
        focus_tile(&new);
    }
}

fn fresh_designer(args: Value) {
    let ctx = ab::context();
    let Some(old) = args["chat"].as_str().map(str::to_owned) else { return };
    if ctx["data"]["starting_designer"] == true { return; }
    if !idle_designer(&ctx, &old) {
        ab::notify("Wait for Designer to finish and clear any unsent draft or attachments first.");
        return;
    }
    let chat = ctx["chats"].as_array().unwrap().iter().find(|c| c["id"] == old).unwrap();
    let pick = &ctx["data"]["model_selection"][old.as_str()];
    let pick = if pick.is_object() { pick } else { chat };
    let effort = pick["effort"].clone();
    ab::data("starting_designer", true);
    ab::daemon_on(Some("mac"), "chat_new", json!({
        "name":"Designer", "kind":chat["kind"], "dir":chat["dir"],
        "agent":pick["agent"], "model":pick["model"], "auto_name":false
    }), move |r, err| {
        if let Some(id) = r["stdout"].as_str().and_then(|s| s.split_whitespace().next()).filter(|id| err.is_none() && *id != old) {
            finish_designer(old, id.to_string(), effort, 75);
        } else {
            ab::data("starting_designer", false);
            ab::notify(format!("Could not start Designer: {}", err.unwrap_or_else(|| "missing chat ID".into())));
        }
    });
}

// A companion is a normal chat. Never identify the new tile by timing, name or directory:
// concurrent starts can share all three. Only the daemon's returned chat ID is authoritative.
fn local_agent(ctx: &Value, id: &str) -> Option<Value> {
    ctx["chats"].as_array()?.iter().find(|c| {
        c["id"] == id && c["open"] == true && c["host"] == "mac" && c["dir"].is_string()
            && ctx["state"]["orchestrator_chat"] != id
            && !c["dir"].as_str().unwrap_or("").ends_with("/state/settings")
    }).cloned()
}

fn companion_ready(source: String, id: String, group: Value, effort: Value, tries: usize) {
    let ctx = ab::context();
    if local_agent(&ctx, &id).is_none() {
        if tries > 0 {
            ab::after(200, move || companion_ready(source, id, group, effort, tries - 1));
        } else {
            ab::data("companion_start", Value::Null);
            ab::notify("The new agent hasn't appeared yet. Check the sidebar before trying again.");
        }
        return;
    }
    ab::data("companion_start", Value::Null);
    if local_agent(&ctx,&source).is_none() {
        return ab::notify("The source tile closed. The new chat is independent.");
    }
    let st = &ctx["state"];
    let mut links = obj(&st["companions"]);
    links[source.as_str()] = group.clone();
    links[id.as_str()] = group;
    ab::set("companions", links);
    let color = st[format!("tile_color:{source}").as_str()].clone();
    if color.is_number() { ab::set(&format!("tile_color:{id}"), color); }
    let tab = st["tile_tab"][source.as_str()].as_str().map(str::to_owned).unwrap_or_else(cur_tab);
    let mut homes = obj(&st["tile_tab"]);
    homes[id.as_str()] = json!(tab);
    ab::set("tile_tab", homes);
    if effort.is_string() { ab::run(json!({"do":"model.select","chat":id,"effort":effort})); }
    ab::run(json!({"do":"browser.companion","source":source,"chat":id}));
    ab::after(90, move || {
        let ctx = ab::context();
        if local_agent(&ctx,&id).is_none() { return; }
        ab::run(json!("tiles.pin_all"));
        if cur_tab() == tab && selected().as_deref() == Some(source.as_str()) {
            set_selected(&id);
            focus_tile(&id);
            if let Some(cell) = assignment().get(&id) {
                scroll_to(*cell, main_w(&ctx), ctx["app"]["window"]["height"].as_f64().unwrap_or(1000.0));
            }
        }
    });
}

fn launch_companion(source: String, dir: String) {
    let ctx = ab::context();
    let Some(c) = local_agent(&ctx, &source) else {
        ab::data("companion_start", Value::Null);
        return;
    };
    let old = &ctx["state"]["companions"][source.as_str()];
    let group = if old.is_object() { old.clone() } else {
        json!({"root":source,"feature":c["name"],"dir":dir})
    };
    let pick = &ctx["data"]["model_selection"][source.as_str()];
    let pick = if pick.is_object() { pick } else { &c };
    let effort = pick["effort"].clone();
    ab::daemon_on(Some("mac"), "chat_new", json!({
        "name":"New chat","kind":"primary","dir":dir,"agent":pick["agent"],"model":pick["model"],"auto_name":true
    }), move |r, err| {
        if let Some(id) = r["stdout"].as_str().and_then(|s| s.split_whitespace().next())
            .filter(|id| err.is_none() && *id != source && id.len() == 36 && id.chars().all(|c| c.is_ascii_hexdigit() || c == '-')) {
            companion_ready(source, id.to_owned(), group, effort, 75);
        } else {
            ab::data("companion_start", Value::Null);
            ab::notify(format!("Couldn't confirm a companion. Check the sidebar. {}",err.unwrap_or_default()));
        }
    });
}

// The existing checkout already owns its current HEAD. Passing --branch would create another worktree.
fn request_companion(source: String) {
    let ctx = ab::context();
    if ctx["data"]["companion_start"].is_string() { return; }
    let Some(c) = local_agent(&ctx, &source) else { return };
    let Some(dir) = ctx["state"]["companions"][source.as_str()]["dir"].as_str()
        .or_else(|| c["dir"].as_str()).filter(|d| !d.is_empty()) else {
        return ab::notify("This agent has no checkout to share.");
    };
    ab::data("tile_tool", Value::Null);
    ab::data("companion_start", json!(source));
    launch_companion(source,dir.to_owned());
}

// Resolve the host before the folder. The worktree cache includes disconnected
// machines, and the same project (even the same path) can exist on two hosts.
fn agent_target(ctx: &Value, args: &Value, repo: &str) -> Result<(String, String), String> {
    let app = &ctx["app"];
    let local = app["local_host"].as_str().unwrap_or("mac");
    let host = app["default_host"].as_str().unwrap_or(local);
    if app["hosts_up"][host] != true {
        return Err(format!("Can't start an agent on {host}. It's disconnected."));
    }
    let daemon = &ctx["settings"]["daemon"];
    let projects = &daemon["local_projects"];
    let dir = if let Some(path) = args["dir"].as_str() {
        path.to_owned()
    } else if host == local && projects.is_object() {
        projects[repo]["primary"].as_str().ok_or_else(|| format!("Choose a local folder for {repo} first."))?.to_owned()
    } else {
        ctx["worktrees"].as_array().into_iter().flatten()
            .find(|w| w["host"] == host && w["repo"] == repo && w["is_primary"] == true)
            .and_then(|w| w["path"].as_str())
            .or_else(|| daemon["hosts"][host]["repos"][repo]["primary"].as_str())
            .or_else(|| daemon["repos"][repo]["primary"].as_str())
            .map(str::to_owned).unwrap_or_else(|| format!("~/code/{repo}"))
    };
    Ok((host.to_owned(), dir))
}

// Reserve an empty cell immediately, without adding a fake chat to the saved layout.
// Several launches may overlap. Only a matching daemon reply can claim its reservation.
fn reserve_agent(ctx: &Value) -> String {
    let st = &ctx["state"];
    let tab = st["tab_cur"].as_str().unwrap_or("work");
    let w = main_w(ctx);
    let wh = ctx["app"]["window"]["height"].as_f64().unwrap_or(1000.);
    let cols = grid_cols(w);
    // A reconnect can restore a chat before the saved slots catch up. Reserve against
    // the actual span-aware layout so we never start underneath an existing tile.
    let layout = assignment();
    if to_map(&st["tile_slots"]) != layout { save(&layout); }
    let mut used = cover(&layout, cols);
    let drawn = covered_cells(&used, cols, wh);
    let mut starts = obj(&ctx["data"]["agent_starts"]);
    for p in starts.as_object().unwrap().values().filter(|p| p["tab"] == tab) {
        if let Some(i) = p["cell"].as_i64() { used.insert(i, String::new()); }
    }
    let total = covered_cells(&used, cols, wh);
    let cell = st["tab_sel"][tab].as_str().and_then(empty_cell)
        .filter(|i| (0..total).contains(i) && !used.contains_key(i))
        .unwrap_or_else(|| (0..).find(|i| !used.contains_key(i)).unwrap());
    let seq = ctx["data"]["tile_focus_seq"].as_u64().unwrap_or(0) + 1;
    let key = seq.to_string();
    starts[&key] = json!({"tab":tab,"cell":cell,"at":ctx["now"]});
    ab::data("agent_starts", starts);
    ab::data("tile_focus_seq", seq);
    // The New tile menu also arms the generic next-tile handler. This launch owns its own focus.
    ab::set("tile_adopt", Value::Null);
    let mut sel = obj(&st["tab_sel"]);
    sel[tab] = json!(format!("cell:{cell}"));
    ab::set("tab_sel", sel);
    ab::run(json!({"do":"focus","area":"none"}));
    scroll_to(cell, w, wh);
    if cell >= drawn {
        // Several quick presses can add a row beyond the existing scroll bounds.
        let tab = tab.to_owned();
        ab::after(40, move || {
            let ctx = ab::context();
            if ctx["data"]["tile_focus_seq"] == seq && cur_tab() == tab && selected() == Some(format!("cell:{cell}")) {
                scroll_to(cell, w, wh);
            }
        });
    }
    key
}

// A model can arrive before the RPC reply, or vice versa. Join them by chat ID,
// never by open count, arrival order or the currently selected project.
fn finish_agents(ctx: &Value) {
    let Some(starts) = ctx["data"]["agent_starts"].as_object().filter(|m| !m.is_empty()) else { return };
    let mut remaining = starts.clone();
    let st = &ctx["state"];
    let cur = st["tab_cur"].as_str().unwrap_or("work");
    let mut homes = obj(&st["tile_tab"]);
    let mut tabs = obj(&st["tab_slots"]);
    let mut selections = obj(&st["tab_sel"]);
    let mut focus = None;
    let mut placed = false;
    for (key, p) in starts {
        let id = p["chat"].as_str().unwrap_or("");
        if id.is_empty() || !ctx["chats"].as_array().into_iter().flatten().any(|c| c["id"] == id && c["open"] == true) {
            if ctx["now"].as_f64().unwrap_or(0.) - p["at"].as_f64().unwrap_or(0.) > 60. {
                remaining.remove(key);
                ab::notify("Agent startup hasn't been confirmed. Check the sidebar before retrying.");
            }
            continue;
        }
        remaining.remove(key);
        let tab = p["tab"].as_str().unwrap_or(cur);
        if tab != cur && !st["tile_tabs"].as_array().into_iter().flatten().any(|t| t["id"] == tab) { continue; }
        let cell = p["cell"].as_i64().unwrap_or(0);
        homes[id] = json!(tab);
        let mut slots = to_map(&tabs[tab]);
        slots.remove(id);
        // Keep any tile the user moved into this space during startup.
        let taken = cover(&slots, grid_cols(main_w(ctx)));
        let dest = if taken.contains_key(&cell) { (0..).find(|i| !taken.contains_key(i)).unwrap() } else { cell };
        slots.insert(id.to_owned(), dest);
        tabs[tab] = to_value(&slots);
        placed = true;
        if tab != cur && selections[tab] == format!("cell:{cell}") {
            selections[tab] = json!(id);
        }
        if tab == cur && st["tab_sel"][cur] == format!("cell:{cell}")
            && ctx["data"]["tile_focus_seq"].as_u64() == key.parse().ok()
            && ctx["app"]["focus_tile"].is_null() && ctx["app"]["focus_area"].as_str().unwrap_or("").is_empty() {
            focus = Some((id, dest));
        }
    }
    if remaining.len() != starts.len() { ab::data("agent_starts", remaining); }
    if !placed { return; }
    if selections != st["tab_sel"] { ab::set("tab_sel", selections); }
    ab::set("tile_tab", homes);
    ab::set("tab_slots", tabs);
    ab::run(json!("tiles.pin_all"));
    if let Some((id, dest)) = focus {
        // The old composer was blurred on key-down. No second blur, 150ms focus
        // timer or 300ms delayed jump is necessary when the real composer arrives.
        set_selected(id);
        ab::run(json!({"do":"focus","area":"composer","chat":id}));
        scroll_to(dest, main_w(ctx), ctx["app"]["window"]["height"].as_f64().unwrap_or(1000.));
    }
}

fn start_agent(args: &Value, repo: &str, ctx: &Value) {
    let (host, dir) = match agent_target(ctx, args, repo) {
        Ok(target) => target,
        Err(reason) => {
            ab::set("tile_adopt", Value::Null);
            return ab::notify(reason);
        }
    };
    let key = reserve_agent(ctx);
    let settings = &ctx["settings"];
    let na = &settings["new_agent"];
    // Use the same daemon request as chat.new, with an explicit host and a
    // reply so the tile can report an error even if the status bar changes.
    ab::daemon_on(Some(&host), "chat_new", json!({
        "name": settings["strings"]["new_chat_name"].as_str().unwrap_or("New chat"),
        "kind": settings["chat"]["new_kind_in_folder"].as_str().unwrap_or("primary"),
        "auto_name": true, "dir": dir,
        "agent": na["agent"].as_str().unwrap_or("claude"),
        "model": na["model"].as_str().unwrap_or("claude-opus-5-5")
    }), move |reply, error| {
        let ctx = ab::context();
        let mut starts = obj(&ctx["data"]["agent_starts"]);
        if starts[&key].is_null() { return; }
        if let Some(id) = reply["stdout"].as_str().and_then(|s| s.split_whitespace().next()).filter(|_| error.is_none()) {
            // Set the home tab before the first open model can claim this chat elsewhere.
            let mut homes = obj(&ctx["state"]["tile_tab"]);
            let tab = &starts[&key]["tab"];
            if ctx["state"]["tile_tabs"].as_array().is_some_and(|tabs| tabs.iter().any(|t| t["id"] == *tab)) {
                homes[id] = tab.clone();
                ab::set("tile_tab", homes);
            }
            starts[&key]["chat"] = json!(id);
            ab::data("agent_starts", starts);
            finish_agents(&ab::context());
            return;
        }
        starts.as_object_mut().unwrap().remove(&key);
        ab::data("agent_starts", starts);
        let reason = error.unwrap_or_else(|| "No chat ID returned. Check the sidebar before retrying.".into());
        ab::notify(format!("Couldn't start an agent in {dir}. {reason}"));
    });
}


fn init() {
    ab::action("tiles.leave_companions", |args,_| {
        let Some(id) = args["chat"].as_str() else { return };
        let ctx = ab::context();
        if ctx["data"]["companion_start"].is_string() { return; }
        let mut links = obj(&ctx["state"]["companions"]);
        let Some(entries) = links.as_object_mut() else { return };
        let Some(group) = entries.remove(id) else { return };
        let mut peers: Vec<_> = entries.keys().filter(|k| entries[*k] == group).cloned().collect();
        if peers.len() == 1 {
            entries.remove(&peers[0]);
        } else if group["root"] == id {
            peers.sort();
            for peer in &peers { entries.get_mut(peer).unwrap()["root"] = json!(peers[0]); }
        }
        ab::set("companions",links);
        ab::set(&format!("tile_color:{id}"),Value::Null);
        ab::run(json!("tiles.pin_all"));
        ab::notify("Left the companion group. The checkout and existing chats are unchanged.");
    });
    ab::action("tiles.companion", |args,_| {
        if let Some(id) = args["chat"].as_str() { request_companion(id.to_owned()); }
    });
    // Toolbar navigation never changes the keyboard responder or grid selection.
    ab::action("tiles.toolbar", |args, _| {
        let ctx = ab::context();
        let Some(id) = selected() else { return };
        if local_agent(&ctx, &id).is_none() || ctx["app"]["drag"]["kind"] == "tile" { return; }
        let actions: &[&str] = if ctx["state"]["companions"][id.as_str()].is_object() {
            &["sync","leave","add"]
        } else { &["add"] };
        let n = actions.len();
        if n == 0 { return; }
        let cursor = &ctx["data"]["tile_tool"];
        let at = actions.iter().position(|a| cursor["id"] == id && cursor["action"] == *a);
        let next = match args["dir"].as_str() {
            Some("left") => (at.unwrap_or(0) + n - 1) % n,
            Some("right") => at.map_or(0, |i| (i + 1) % n),
            Some("activate") => {
                let Some(i) = at else { return };
                ab::data("tile_tool", Value::Null);
                let action = match actions[i] {
                    "add" => json!({"do":"tiles.companion","chat":id}),
                    "leave" => json!({"do":"tiles.leave_companions","chat":id}),
                    "sync" => json!({"do":"companions.sync","chat":id}),
                    _ => return,
                };
                ab::run(action);
                return;
            }
            _ => return,
        };
        if at == Some(next) { return; }
        ab::data("tile_tool",json!({"id":id,"action":actions[next]}));
    });

    ab::action("tiles.fresh_designer", |args, _| fresh_designer(args));
    ab::action("tiles.move", |args, _| {
        let dragged = args["dragged"].as_str().unwrap_or("").to_string();
        let to = args["to"].as_i64().or(args["to"].as_str().and_then(|s| s.parse().ok())).unwrap_or(-1);
        if dragged.is_empty() || to < 0 {
            return;
        }
        let mut m = assignment();
        let Some(from) = m.get(&dragged).copied() else { return };
        if from == to {
            return;
        }
        let cols = grid_cols(main_w(&ab::context()));
        let (w, h) = spans().get(&dragged).copied().unwrap_or((1, 1));
        let to = to.min(to - to % cols + cols - w.min(cols));
        place(&mut m, &dragged, to, w.min(cols), h, cols);
        save(&m);
    });
    // A new shell tile in ~/code/redo: its own terminal key, so it never shares a screen with another tile.
    ab::action("tiles.new_terminal", |args, _| {
        // No folder given: the repo picked in the New tile list (state.agent_repo; turtwig unless changed), as New agent.
        let repo = ab::context()["state"]["agent_repo"].as_str().unwrap_or("turtwig").to_string();
        let cwd = args["cwd"].as_str().map(|c| c.to_string()).unwrap_or_else(|| project_folder(&repo));
        // A full path: tmux takes the folder literally, so "~/code/redo" started the shell in the home folder.
        let cwd = match cwd.strip_prefix("~/") {
            Some(rest) => {
                let home = ab::call_sync("env", json!({"name": "HOME"})).ok().and_then(|v| v.as_str().map(str::to_string)).unwrap_or_default();
                if home.is_empty() { cwd } else { format!("{home}/{rest}") }
            }
            None => cwd,
        };
        let now = ab::context()["now"].as_f64().unwrap_or(0.0);
        let id = format!("t{}", (now * 1000.0) as i64 % 100_000_000);
        let mut list = term_tiles();
        let n = list.len() + 1;
        let label = format!("Terminal {n}");
        list.push(json!({ "id": id, "label": label, "cwd": cwd }));
        ab::set("term_tiles", Value::Array(list));
        ab::run(json!({ "do": "terminal.new", "path": cwd.clone(), "id": id.clone(), "label": label, "cwd": cwd, "host": "mac" }));
        want_adopt();
        ab::run(json!("tiles.pin_all"));
    });
    ab::action("tiles.close_terminal", |args, _| {
        let id = args["id"].as_str().unwrap_or("").to_string();
        let mut list = term_tiles();
        let Some(at) = list.iter().position(|t| t["id"] == id && t["kind"].as_str().unwrap_or("").is_empty()) else { return };
        let tile = list.remove(at);
        ab::run(json!({ "do": "terminal.close", "path": tile["cwd"], "id": id }));
        ab::set("term_tiles", Value::Array(list));
        compact_closed(Some(&format!("term:{id}")));
    });
    // Lock in today's positions so tiles don't reshuffle as chats open and close.
    // The New tile list runs this first: the tile it opens is selected and takes typing (adopt_new).
    ab::action("tiles.adopt", |_, _| want_adopt());
    ab::action("tiles.pin_all", |_, _| {
        let ctx = ab::context();
        // Don't replace a saved layout with just the terminal tiles while
        // reconnecting. The focus timer will retry when the host is ready.
        if ctx["app"]["connected"] != true && ctx["chats"].as_array().is_none_or(|a| a.is_empty())
            && ctx["state"]["tile_slots"].as_object().is_some_and(|o| o.keys().any(|id| !id.starts_with("term:"))) { return; }
        let mut m = assignment();
        if ctx["browser"]["detached"] == true && selected().as_deref() == Some("term:browser") {
            let id = m.iter().min_by_key(|(_,slot)| **slot).map(|(id,_)| id.as_str()).unwrap_or("cell:0");
            let mut sel = obj(&ctx["state"]["tab_sel"]);
            sel[cur_tab().as_str()] = json!(id);
            // This is a fallback highlight, not a request to switch the detached
            // browser to that agent's tabs.
            ab::data("browser_last_sel", json!(id));
            ab::set("tab_sel", sel);
        }
        adopt_new(&mut m);
        save(&m);
    });
    // A new agent (settings new_agent: GPT-6.3 Astra) in the repo picked in the New tile list, with a "Starting agent…" placeholder tile until it lands.
    // {repo?, dir?}: another repo's primary checkout instead (dir: where it is when no chat has run there yet).
    ab::action("tiles.new_agent", |args, ctx| {
        // No repo given: the one picked in the New tile list (state.agent_repo; turtwig unless changed).
        let picked = ctx["state"]["agent_repo"].as_str().unwrap_or("turtwig").to_string();
        let repo = args["repo"].as_str().unwrap_or(&picked);
        start_agent(&args, repo, &ctx);
    });
    // Other scripts (the orchestrator) show the same placeholder.
    ab::action("tiles.pending", |args, _| {
        mark_pending(args["label"].as_str().unwrap_or("Starting…"));
    });
    ab::action("tiles.open_designer", |_, _| {
        want_adopt();
        ab::set("designer_open", json!(true));
        ab::run(json!("tiles.pin_all"));
    });
    ab::action("tiles.close_designer", |_, _| {
        ab::set("designer_open", json!(false));
        let mut m = assignment();
        m.remove("term:designer");
        save(&m);
        if ab::context()["state"]["focus_term"].as_str() == Some("designer") {
            ab::set("focus_term", Value::Null);
        }
    });
    ab::action("tabs.switch", |args, _| {
        note_scroll(&args);
        ensure_tabs();
        let list = tabs();
        let target = args["tab"].as_str().or_else(|| {
            let index = usize::try_from(args["index"].as_u64()?).ok()?;
            list.get(index)?["id"].as_str()
        });
        if let Some(t) = target {
            switch_tab(t);
        }
    });
    // delta ±1: the previous / next tab, wrapping around.
    ab::action("tabs.next", |args, _| {
        note_scroll(&args);
        ensure_tabs();
        let list = tabs();
        if list.is_empty() {
            return;
        }
        let cur = cur_tab();
        let i = list.iter().position(|t| t["id"].as_str() == Some(cur.as_str())).unwrap_or(0) as i64;
        let d = args["delta"].as_i64().or(args["delta"].as_str().and_then(|s| s.parse().ok())).unwrap_or(1);
        let n = list.len() as i64;
        let j = ((i + d) % n + n) % n;
        if let Some(t) = list[j as usize]["id"].as_str() {
            switch_tab(t);
        }
    });
    ab::action("tabs.add", |_, _| {
        ensure_tabs();
        let mut list = tabs();
        let now = ab::context()["now"].as_f64().unwrap_or(0.0);
        let id = format!("tab{}", (now * 1000.0) as i64 % 1_000_000_000);
        let mut k = list.len() + 1;
        while list.iter().any(|t| t["name"].as_str() == Some(format!("Tab {k}").as_str())) {
            k += 1;
        }
        let name = format!("Tab {k}");
        list.push(json!({ "id": id, "name": name, "fixed": false }));
        ab::set("tile_tabs", Value::Array(list));
        switch_tab(&id);
        // Straight into renaming it.
        ab::set("tiletab_edit_name", json!(name));
        ab::set("tiletab_edit", json!(id));
    });
    ab::action("tabs.rename", |args, _| {
        let id = args["tab"].as_str().unwrap_or("");
        let name = args["name"].as_str().unwrap_or("").trim().to_string();
        if name.is_empty() {
            return;
        }
        let list: Vec<Value> = tabs().into_iter().map(|mut t| { if t["id"].as_str() == Some(id) { t["name"] = json!(name); } t }).collect();
        ab::set("tile_tabs", Value::Array(list));
    });
    // Move left / right in the tab row.
    ab::action("tabs.move", |args, _| {
        let id = args["tab"].as_str().unwrap_or("");
        let d = args["delta"].as_i64().or(args["delta"].as_str().and_then(|s| s.parse().ok())).unwrap_or(0);
        let mut list = tabs();
        let Some(i) = list.iter().position(|t| t["id"].as_str() == Some(id)) else { return };
        let j = i as i64 + d;
        if j < 0 || j >= list.len() as i64 {
            return;
        }
        list.swap(i, j as usize);
        ab::set("tile_tabs", Value::Array(list));
    });
    // A tab dragged onto another: before or after it (zone from drop_zones edges_x).
    ab::action("tabs.reorder", |args, _| {
        let dragged = args["dragged"].as_str().unwrap_or("").to_string();
        let target = args["target"].as_str().unwrap_or("").to_string();
        if dragged.is_empty() || dragged == target {
            return;
        }
        let mut list = tabs();
        let Some(i) = list.iter().position(|t| t["id"].as_str() == Some(dragged.as_str())) else { return };
        let item = list.remove(i);
        let Some(j) = list.iter().position(|t| t["id"].as_str() == Some(target.as_str())) else { return };
        let at = if args["zone"].as_str() == Some("after") { j + 1 } else { j };
        list.insert(at, item);
        ab::set("tile_tabs", Value::Array(list));
    });
    // Only tabs you added can go; their tiles move to Work.
    ab::action("tabs.delete", |args, _| {
        let id = args["tab"].as_str().unwrap_or("").to_string();
        let list = tabs();
        let Some(t) = list.iter().find(|t| t["id"].as_str() == Some(id.as_str())) else { return };
        if t["fixed"].as_bool() == Some(true) {
            return;
        }
        if cur_tab() == id {
            switch_tab("work");
        }
        let st = ab::context()["state"].clone();
        let mut tt = obj(&st["tile_tab"]);
        let mut ts = obj(&st["tab_slots"]);
        let mut work = obj(&ts["work"]);
        let moving: Vec<String> = tt.as_object().map(|o| o.iter().filter(|(_, v)| v.as_str() == Some(id.as_str())).map(|(k, _)| k.clone()).collect()).unwrap_or_default();
        for k in moving {
            tt[k.as_str()] = json!("work");
            let mut free = 0i64;
            while work.as_object().map_or(false, |o| o.values().any(|v| v.as_i64() == Some(free))) {
                free += 1;
            }
            work[k.as_str()] = json!(free);
        }
        ts["work"] = work.clone();
        if let Some(o) = ts.as_object_mut() {
            o.remove(&id);
        }
        ab::set("tile_tab", tt);
        ab::set("tab_slots", ts);
        if cur_tab() == "work" {
            ab::set("tile_slots", work);
            let m = assignment();
            save(&m);
        }
        ab::set("tile_tabs", Value::Array(list.into_iter().filter(|t| t["id"].as_str() != Some(id.as_str())).collect()));
    });
    // A tile dropped on a tab: it moves to that tab's first free cell.
    ab::action("tiles.to_tab", |args, _| {
        // A drop passes the tile as `dragged`.
        let tile = args["tile"].as_str().or(args["dragged"].as_str()).unwrap_or("").to_string();
        let tab = args["tab"].as_str().unwrap_or("").to_string();
        if tile.is_empty() || tab.is_empty() || tab == cur_tab() {
            return;
        }
        let st = ab::context()["state"].clone();
        let mut tt = obj(&st["tile_tab"]);
        tt[tile.as_str()] = json!(tab);
        ab::set("tile_tab", tt);
        let mut ts = obj(&st["tab_slots"]);
        let mut dest = obj(&ts[tab.as_str()]);
        if let Some(o) = dest.as_object_mut() {
            o.remove(&tile);
        }
        let mut free = 0i64;
        while dest.as_object().map_or(false, |o| o.values().any(|v| v.as_i64() == Some(free))) {
            free += 1;
        }
        dest[tile.as_str()] = json!(free);
        ts[tab.as_str()] = dest;
        ab::set("tab_slots", ts);
        let m = assignment();
        save(&m);
        if selected().as_deref() == Some(tile.as_str()) {
            let mut sel = obj(&ab::context()["state"]["tab_sel"]);
            if let Some(o) = sel.as_object_mut() {
                o.remove(&cur_tab());
            }
            ab::set("tab_sel", sel);
        }
        let mut sel = obj(&ab::context()["state"]["tab_sel"]);
        sel[tab.as_str()] = json!(tile);
        ab::set("tab_sel", sel);
    });
    // A standalone folder can have a selected tile without a matching worktree.
    // Never fall through to another worktree's chat when closing from the grid.
    ab::action("tiles.close_selected", |_, ctx| {
        let st = &ctx["state"];
        let tab = st["tab_cur"].as_str().unwrap_or("work");
        let Some(id) = st["tab_sel"][tab].as_str() else { return };
        // Close only the outlined tile. If focus just moved, let the ring catch
        // up first. Never close the workspace's previous chat as a fallback.
        if !st["tile_slots"][id].is_number() || st["tile_tab"][id].as_str().is_some_and(|owner| owner != tab)
            || ctx["app"]["focus_tile"].as_str().is_some_and(|focused| focused != id) {
            return;
        }
        if let Some(term) = id.strip_prefix("term:") {
            if st["term_tiles"].as_array().into_iter().flatten().any(|t| t["id"] == term && t["kind"].as_str().unwrap_or("").is_empty()) {
                ab::run(json!({"do":"tiles.close_terminal", "id":term}));
            }
            return;
        }
        let Some(chat) = ctx["chats"].as_array().into_iter().flatten().find(|c| c["id"] == id && c["open"] == true) else { return };
        let close = json!({"do":"chat.close", "chat":id});
        if matches!(chat["state"].as_str(), Some("working" | "waiting")) {
            ab::run(json!({
                "do":"confirm", "title":format!("Stop “{}”?", chat["name"].as_str().unwrap_or("this agent")),
                "text":"Closing this tile stops the agent. You can reopen the chat from History.",
                "confirm":"Stop and close", "cancel":"Keep it running", "then":close
            }));
        } else {
            ab::run(close);
        }
    });
    // Select a tile in the current tab (the accent ring); focus: also put typing in its box.
    ab::action("tiles.select", |args, _| {
        let id = args["id"].as_str().unwrap_or("").to_string();
        if id.is_empty() || selected().as_deref() == Some(id.as_str()) && args["focus"].as_bool() != Some(true) {
            return;
        }
        set_selected(&id);
        if args["focus"].as_bool() == Some(true) {
            focus_tile(&id);
        } else {
            ab::run(json!({"do":"focus", "area":"none", "unless_tile":id}));
        }
    });
    // Show a tile from anywhere (the sidebar, a flag): switch to its tab, select it, put typing in its box
    // and scroll the page to it.
    ab::action("tiles.reveal", |args, _| {
        let id = args["id"].as_str().unwrap_or("").to_string();
        if id.is_empty() {
            return;
        }
        let w = args["w"].as_f64().or(args["w"].as_str().and_then(|s| s.parse().ok())).unwrap_or(1200.0);
        if ab::context()["state"]["tile_w"].as_f64() != Some(w) { ab::set("tile_w", json!(w)); }
        let wh = args["wh"].as_f64().or(args["wh"].as_str().and_then(|s| s.parse().ok())).unwrap_or(1000.0);
        if let Some(tab) = ab::context()["state"]["tile_tab"][id.as_str()].as_str() {
            switch_tab(tab);
        }
        set_selected(&id);
        focus_tile(&id);
        if let Some(cell) = assignment().get(&id) {
            scroll_to(*cell, w, wh);
        }
    });
    // ctrl-cmd-arrows: the nearest tile that way in this tab.
    ab::action("tiles.nav", |args, _| {
        let w = args["w"].as_f64().or(args["w"].as_str().and_then(|s| s.parse().ok())).unwrap_or(1200.0);
        if ab::context()["state"]["tile_w"].as_f64() != Some(w) { ab::set("tile_w", json!(w)); }
        let wh = args["wh"].as_f64().or(args["wh"].as_str().and_then(|s| s.parse().ok())).unwrap_or(1000.0);
        let cols = grid_cols(w);
        let m = assignment();
        if m.is_empty() {
            return;
        }
        let mut by_cell: BTreeMap<i64, String> = cover(&m, cols);
        // The grid's empty cells can be selected too ("cell:N"): the New tile box shows in the selected one.
        for i in 0..grid_cells(&m, cols, wh) {
            by_cell.entry(i).or_insert_with(|| format!("cell:{i}"));
        }
        let cur = selected().and_then(|id| m.get(&id).copied().or_else(|| empty_cell(&id).filter(|i| by_cell.get(i) == Some(&id))));
        let Some(c) = cur else {
            let (cell, id) = by_cell.iter().find(|(_, i)| !i.starts_with("cell:")).map(|(c, i)| (*c, i.clone())).unwrap();
            set_selected(&id);
            focus_tile(&id);
            scroll_to(cell, w, wh);
            return;
        };
        let (row, col) = (c / cols, c % cols);
        let me = by_cell[&c].clone();
        let (sw, sh) = if me.starts_with("cell:") { (1, 1) } else { size_at(&spans(), &me, c, cols) };
        let dir = args["dir"].as_str().unwrap_or("");
        let other = |k: &i64| by_cell[k] != me;
        let pick = match dir {
            "left" => by_cell.range(..c).filter(|(k, _)| other(k) && *k / cols >= row).next_back().map(|(k, _)| *k)
                .or_else(|| by_cell.range(..c).filter(|(k, _)| other(k)).next_back().map(|(k, _)| *k)),
            "right" => (c + sw..).take_while(|k| *k / cols == row).find(|k| by_cell.contains_key(k) && other(k))
                .or_else(|| by_cell.range(c + 1..).find(|(k, _)| other(k)).map(|(k, _)| *k)),
            "up" | "down" => {
                let rows: Vec<i64> = if dir == "up" { (0..row).rev().collect() } else { (row + sh..=row + sh + 64).collect() };
                rows.into_iter().find_map(|r| {
                    by_cell.keys().filter(|k| *k / cols == r && other(k)).min_by_key(|k| ((*k % cols) - col).abs()).copied()
                })
            }
            _ => None,
        };
        if let Some(cell) = pick {
            let id = by_cell[&cell].clone();
            // A spanned tile is scrolled to by its top-left cell.
            let cell = m.get(&id).copied().unwrap_or(cell);
            set_selected(&id);
            focus_tile(&id);
            scroll_to(cell, w, wh);
        }
    });
    // ⌥1…⌥9, ⌥0, then ⌥A…⌥Z: jump to grid cell `cell` (0-based) on this tab. A tile there is selected and
    // takes typing; an empty cell is selected and shows the New tile box.
    ab::action("tiles.jump", |args, _| {
        let w = args["w"].as_f64().or(args["w"].as_str().and_then(|s| s.parse().ok())).unwrap_or(1200.0);
        if ab::context()["state"]["tile_w"].as_f64() != Some(w) { ab::set("tile_w", json!(w)); }
        let wh = args["wh"].as_f64().or(args["wh"].as_str().and_then(|s| s.parse().ok())).unwrap_or(1000.0);
        let Some(cell) = args["cell"].as_i64().or(args["cell"].as_str().and_then(|s| s.parse().ok())) else { return };
        let m = assignment();
        let cov = cover(&m, grid_cols(w));
        let id = match cov.get(&cell) {
            Some(id) => id.clone(),
            None if cell < grid_cells(&m, grid_cols(w), wh) => format!("cell:{cell}"),
            None => return,
        };
        set_selected(&id);
        focus_tile(&id);
        scroll_to(cell, w, wh);
    });
    // ctrl-alt-arrows: move the selected tile one cell, swapping with any tile already there.
    ab::action("tiles.shift", |args, _| {
        let w = args["w"].as_f64().or(args["w"].as_str().and_then(|s| s.parse().ok())).unwrap_or(1200.0);
        if ab::context()["state"]["tile_w"].as_f64() != Some(w) { ab::set("tile_w", json!(w)); }
        let wh = args["wh"].as_f64().or(args["wh"].as_str().and_then(|s| s.parse().ok())).unwrap_or(1000.0);
        let cols = grid_cols(w);
        let mut m = assignment();
        let Some(id) = selected().filter(|id| m.contains_key(id)) else { return };
        let from = m[&id];
        let (tw, th) = size_at(&spans(), &id, from, cols);
        let to = match args["dir"].as_str().unwrap_or("") {
            "left" if from % cols > 0 => from - 1,
            "right" if from % cols + tw < cols => from + 1,
            "up" if from >= cols => from - cols,
            // Down may open one new row below the others (leaving its old cells free), never more.
            "down" => {
                let others: BTreeMap<String, i64> = m.iter().filter(|(k, _)| **k != id).map(|(k, v)| (k.clone(), *v)).collect();
                let last = cover(&others, cols).keys().map(|c| c / cols).max().unwrap_or(0);
                if (from + cols) / cols > last + 1 {
                    return;
                }
                from + cols
            }
            _ => return,
        };
        place(&mut m, &id, to, tw, th, cols);
        save(&m);
        scroll_to(to, w, wh);
        focus_tile(&id);
    });
    // ⌃⌘⇧ arrows: grow the selected tile one cell toward that side; ⌃⌥⌘⇧ arrows: pull that side back in.
    // Growing takes the whole next column (or row) beside it; tiles there move to free cells.
    ab::action("tiles.span", |args, _| {
        let w = args["w"].as_f64().or(args["w"].as_str().and_then(|s| s.parse().ok())).unwrap_or(1200.0);
        if ab::context()["state"]["tile_w"].as_f64() != Some(w) { ab::set("tile_w", json!(w)); }
        let wh = args["wh"].as_f64().or(args["wh"].as_str().and_then(|s| s.parse().ok())).unwrap_or(1000.0);
        let cols = grid_cols(w);
        let mut m = assignment();
        let Some(id) = selected().filter(|id| m.contains_key(id)) else { return };
        let at = m[&id];
        let (cw, ch) = size_at(&spans(), &id, at, cols);
        // Grow: that side moves out one cell (left and up move the tile's top-left cell too). `shrink`:
        // that side comes back in one cell.
        let shrink = args["shrink"].as_bool().unwrap_or(false) || args["shrink"].as_str() == Some("true");
        let (to, nw, nh) = match (args["dir"].as_str().unwrap_or(""), shrink) {
            ("right", false) if at % cols + cw < cols => (at, cw + 1, ch),
            ("left", false) if at % cols > 0 => (at - 1, cw + 1, ch),
            ("down", false) if ch < 6 => (at, cw, ch + 1),
            ("up", false) if at >= cols && ch < 6 => (at - cols, cw, ch + 1),
            ("right", true) if cw > 1 => (at, cw - 1, ch),
            ("left", true) if cw > 1 => (at + 1, cw - 1, ch),
            ("down", true) if ch > 1 => (at, cw, ch - 1),
            ("up", true) if ch > 1 => (at + cols, cw, ch - 1),
            _ => return,
        };
        set_span(&id, nw, nh);
        place(&mut m, &id, to, nw, nh, cols);
        save(&m);
        scroll_to(to, w, wh);
    });
    ab::on("start", |_, _| {
        ensure_tabs();
        preserve_transient_chats();
        ab::every(150, || {
            // Probe just the grid and toolbar. Older hosts still support full snapshots.
            let ctx = ab::call_sync("context.fields", json!([
                "app.window.width", "app.connected", "app.drag.kind", "app.ctrl_shift_held",
                "state.tab_cur", "state.tab_sel", "state.tile_layouts", "state.tile_tab",
                "browser.detached", "data.tile_tool"
            ])).unwrap_or_else(|_| ab::context());
            // Recompute only when the grid changes, never mid-drag.
            let tab = ctx["state"]["tab_cur"].as_str().unwrap_or("work");
            let width = ctx["app"]["layout"]["main-area"]["w"].as_f64()
                .or_else(||ctx["app"]["window"]["width"].as_f64()).unwrap_or(0.);
            if width > 0. && ctx["app"]["connected"] == true && ctx["app"]["drag"]["kind"] != "tile"
                && ctx["state"]["tile_layouts"][tab]["current"] != grid_key(&ctx,grid_cols(width)) {
                ab::run(json!("tiles.pin_all"));
            }
            let cursor = &ctx["data"]["tile_tool"];
            if cursor.is_object() && (ctx["app"]["ctrl_shift_held"] != true
                || cursor["id"].as_str() != ctx["state"]["tab_sel"][tab].as_str()) {
                ab::data("tile_tool", Value::Null);
            }
        });
        ab::run(json!("tiles.pin_all"));
        // Pin the designer's cell whenever it opens (⌘⇧D, the palette button or the New tile menu).
        ab::every(700, || {
            check_pending();
            compact_closed(None);
            preserve_transient_chats();
            let ctx = ab::context();
            let open = ctx["state"]["designer_open"].as_bool() == Some(true);
            // Placed: it has a cell here, or it lives on another tab.
            let home = ctx["state"]["tile_tab"]["term:designer"].as_str().map(|t| t.to_string());
            let placed = ctx["state"]["tile_slots"]["term:designer"].is_i64() || home.map_or(false, |t| t != cur_tab());
            if open && !placed {
                ab::run(json!("tiles.pin_all"));
                return;
            }
            // Any open tile still without its own color (a chat opened elsewhere, a new terminal) gets one.
            let st = &ctx["state"];
            let slots = st["tile_slots"].as_object().cloned().unwrap_or_default();
            if slots.keys().any(|id| st[format!("tile_color:{id}").as_str()].is_null()) {
                let m: BTreeMap<String, i64> = slots.iter().filter_map(|(k, v)| v.as_i64().map(|i| (k.clone(), i))).collect();
                assign_colors(&m);
            }
        });
    });
    // Follow actual keyboard changes before the grid is painted, including Tab
    // and direct terminal clicks. Drop stale events after tab or focus changes.
    ab::on("tile.focused", |ev, ctx| {
        let Some(id) = ev["id"].as_str() else { return };
        let st = &ctx["state"];
        let tab = st["tab_cur"].as_str().unwrap_or("work");
        if ctx["app"]["focus_tile"] == id && st["tile_slots"][id].is_number()
            && st["tab_sel"][tab] != id && st["tile_tab"][id].as_str().unwrap_or(tab) == tab {
            set_selected(id);
        }
    });
    ab::on("chat.closed", |ev, _| {
        if let Some(id) = ev["id"].as_str() {
            compact_closed(Some(id));
        }
    });
    ab::on("model", |_, ctx| {
        finish_agents(&ctx);
        preserve_transient_chats();
    });
    ab::on("chat.added", |_, _| {
        take_over_replaced();
        ab::run(json!("tiles.pin_all"));
        ab::after(300, check_pending);
    });
}
