//! Toolbars, menus and actions : the Lua-visible behaviour
//! measured in Studio (checks/plugins/ui/README.md) and the ribbon model.

use std::sync::Arc;

use rbx_dom_weak::{InstanceBuilder, WeakDom};

use super::*;
use crate::plugin_host::api::{menus, toolbar};

fn src(name: &str, code: &str) -> PluginSource {
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    dom.insert(root, InstanceBuilder::new("Script").with_name("Main").with_property("Source", code.to_string()));
    PluginSource::Tree { name: format!("user_{name}.lua"), asset_id: None, dom: Arc::new(dom) }
}

fn frames(h: &mut PluginHost, doc: &mut Document, n: usize) {
    for _ in 0..n {
        h.tick(doc, 1.0 / 60.0, true, false);
    }
}

fn out(h: &mut PluginHost) -> Vec<String> {
    h.take_log().into_iter().map(|(_, t)| t.split("  —").next().unwrap_or("").to_string()).collect()
}

fn ribbon(h: &PluginHost, doc: &Document) -> Vec<toolbar::RibbonGroup> {
    toolbar::ribbon(h.edit_lua().unwrap(), doc)
}

#[test]
fn toolbars_group_sort_and_dedupe_as_studio() {
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(src(
        "A",
        r#"
        local tb = plugin:CreateToolbar("UiBar")
        local tb2 = plugin:CreateToolbar("UiBar")
        print("same", tb == tb2, tb.Name, tb.Parent)
        tb:CreateButton("B1", "tip one", "", "One")
        tb2:CreateButton("B2", "tip two", "", "Line1\nLine2")
        tb:CreateButton("B3", "tip three", "", "")
        print("dup", pcall(function() return tb2:CreateButton("B1", "dup", "", "Dup") end))
        for _, n in ipairs({"Zeta", "Alpha", "Mid"}) do plugin:CreateToolbar(n):CreateButton(n, n, "", n) end
        "#,
    ))
    .unwrap();
    h.load(src("B", r#"plugin:CreateToolbar("UiBar"):CreateButton("B1", "other", "", "Other One")"#)).unwrap();
    frames(&mut h, &mut doc, 2);
    let o = out(&mut h);
    assert!(o.iter().any(|l| l == "same true Instance nil"), "{o:?}");
    assert!(
        o.iter().any(|l| l == "dup false Cannot create more than one button with id \"B1\" in toolbar with id \"UiBar\" in plugin with id \"user_A.lua\""),
        "{o:?}"
    );
    let g = ribbon(&h, &doc);
    let names: Vec<&str> = g.iter().map(|g| g.name.as_str()).collect();
    assert_eq!(names, ["Alpha", "Mid", "UiBar", "Zeta", "UiBar"]);
    let labels: Vec<&str> = g[2].buttons.iter().map(|b| b.label.as_str()).collect();
    assert_eq!(labels, ["One", "Line1 Line2", "B3"], "no text: the id");
    assert_eq!(g[4].buttons[0].label, "Other One");
    assert_eq!(g[2].buttons[0].key, "user_A.lua_UiBar_B1");
}

#[test]
fn button_state_is_live_and_destroyed_buttons_stay() {
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(src(
        "A",
        r#"
        local tb = plugin:CreateToolbar("T")
        local a = tb:CreateButton("a", "", "", "A")
        local b = tb:CreateButton("b", "", "", "B")
        a.Click:Connect(function() print("first") end)
        a.Click:Connect(function() print("second") end)
        task.wait()
        a.Icon = "rbxassetid://5"
        a.Enabled = false
        a.ClickableWhenViewportHidden = true
        b:SetActive(true)
        b:Destroy()
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 3);
    let g = ribbon(&h, &doc);
    assert_eq!(g.len(), 1);
    let (a, b) = (&g[0].buttons[0], &g[0].buttons[1]);
    assert_eq!(a.icon, "rbxassetid://5");
    assert!(!a.enabled && a.clickable_when_viewport_hidden);
    assert!(b.active, "SetActive look");
    assert_eq!(g[0].buttons.len(), 2, "a destroyed button stays in the ribbon (measured)");
    // Click: handlers most recently connected first.
    h.trigger(Trigger::Fire(a.r, "Click"));
    frames(&mut h, &mut doc, 1);
    let o = out(&mut h);
    let i1 = o.iter().position(|l| l == "first");
    let i2 = o.iter().position(|l| l == "second");
    assert!(i2 < i1 && i1.is_some(), "most recently connected first: {o:?}");
}

#[test]
fn unloading_removes_toolbars_and_closes_menus() {
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    let id = h
        .load(src(
            "A",
            r#"
            plugin:CreateToolbar("T"):CreateButton("a", "", "", "A")
            local m = plugin:CreatePluginMenu("m", "M", "")
            m:AddNewAction("x", "X", "")
            print("got", m:ShowAsync())
            "#,
        ))
        .unwrap();
    frames(&mut h, &mut doc, 2);
    assert_eq!(menus::open_menus(h.edit_lua().unwrap()).len(), 1);
    h.unload(id);
    frames(&mut h, &mut doc, 2);
    assert!(ribbon(&h, &doc).is_empty());
    assert!(menus::open_menus(h.edit_lua().unwrap()).is_empty());
}

#[test]
fn show_async_yields_returns_then_triggers() {
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(src(
        "A",
        r#"
        local m = plugin:CreatePluginMenu("UiMenu", "Ui Menu", "")
        local a = plugin:CreatePluginAction("UiAct", "Ui Action", "tip", "", true)
        a.Triggered:Connect(function() print("triggered", a.ActionId) end)
        m:AddAction(a)
        m:AddSeparator()
        local sub = plugin:CreatePluginMenu("UiSub", "Sub", "")
        sub:AddNewAction("SubA", "Sub A", "")
        m:AddMenu(sub)
        local empty = plugin:CreatePluginMenu("E", "E", "")
        print("empty", empty:ShowAsync())
        local r = m:ShowAsync()
        print("returned", r and r.ActionId)
        local r2 = m:ShowAsync()
        print("returned2", r2 and r2.ActionId)
        local r3 = m:ShowAsync()
        print("returned3", r3)
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 3);
    let o = out(&mut h);
    assert!(o.iter().any(|l| l == "empty nil"), "{o:?}");
    assert!(!o.iter().any(|l| l.starts_with("returned")), "ShowAsync yields: {o:?}");
    let lua = h.edit_lua().unwrap();
    let open = menus::open_menus(lua);
    assert_eq!(open.len(), 1);
    let view = menus::menu_view(lua, &doc, open[0].menu);
    assert_eq!(view.len(), 3);
    assert!(matches!(&view[2], menus::MenuView::Sub { title, items, .. } if title == "Sub" && items.len() == 1));
    // The harness picks by id; Triggered comes after the return.
    h.trigger(Trigger::parse("plugin-menu:UiAct").unwrap());
    frames(&mut h, &mut doc, 2);
    let o = out(&mut h);
    let ret = o.iter().position(|l| l == "returned user_A.lua_UiAct").expect("returned");
    let trig = o.iter().position(|l| l == "triggered user_A.lua_UiAct").expect("triggered");
    assert!(ret < trig, "{o:?}");
    // By position into the submenu, then dismissed.
    h.trigger(Trigger::parse("plugin-menu:2.1").unwrap());
    frames(&mut h, &mut doc, 2);
    h.trigger(Trigger::parse("plugin-menu:escape").unwrap());
    frames(&mut h, &mut doc, 2);
    let o = out(&mut h);
    assert!(o.iter().any(|l| l == "returned2 user_A.lua_SubA"), "{o:?}");
    assert!(o.iter().any(|l| l == "returned3 nil"), "{o:?}");
}

#[test]
fn stacked_menus_answer_top_first() {
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(src(
        "A",
        r#"
        local m1 = plugin:CreatePluginMenu("m1", "M1", "") m1:AddNewAction("a1", "A1", "")
        local m2 = plugin:CreatePluginMenu("m2", "M2", "") m2:AddNewAction("a2", "A2", "")
        task.spawn(function() print("first", m1:ShowAsync()) end)
        task.wait()
        print("second", m2:ShowAsync())
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 4);
    assert_eq!(menus::open_menus(h.edit_lua().unwrap()).len(), 2);
    h.trigger(Trigger::parse("plugin-menu:escape").unwrap());
    frames(&mut h, &mut doc, 2);
    let o = out(&mut h);
    assert!(o.iter().any(|l| l == "second nil") && !o.iter().any(|l| l.starts_with("first")), "{o:?}");
    h.trigger(Trigger::parse("plugin-menu:escape").unwrap());
    frames(&mut h, &mut doc, 2);
    assert!(out(&mut h).iter().any(|l| l == "first nil"));
}

#[test]
fn actions_by_id_or_action_id_and_binding_flags() {
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(src(
        "A",
        r#"
        local a = plugin:CreatePluginAction("Act", "Text", "Tip", "", true)
        local b = plugin:CreatePluginAction("Hidden", "Hidden", "x", "", false)
        local m = plugin:CreatePluginMenu("m", "M", "")
        m:AddNewAction("New", "New", "")
        a.Triggered:Connect(function() print("act") end)
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 2);
    h.trigger(Trigger::parse("plugin-action:Act").unwrap());
    h.trigger(Trigger::parse("plugin-action:user_A.lua_Act").unwrap());
    frames(&mut h, &mut doc, 1);
    assert_eq!(out(&mut h).iter().filter(|l| *l == "act").count(), 2);
    let bindable: Vec<String> = h
        .ui_items()
        .into_iter()
        .filter_map(|u| match u.kind {
            UiKind::Action { id, allow_binding: true, .. } => Some(id),
            _ => None,
        })
        .collect();
    assert_eq!(bindable, ["Act"], "allowBinding false and AddNewAction actions aren't listed");
}


#[test]
fn active_plugin_mouse_and_coregui_passthrough_with_3d_target() {
    let mut doc = Document::new_place();
    let ws = doc.workspace().unwrap();
    let part = doc.dom.insert(
        ws,
        InstanceBuilder::new("Part")
            .with_name("RightArm")
            .with_property("Locked", false),
    );
    let mut h = PluginHost::default();
    h.load(src(
        "AnimPlugin",
        r#"
        local CoreGui = game:GetService("CoreGui")
        local UIS = game:GetService("UserInputService")
        local sg = Instance.new("ScreenGui")
        sg.Name = "Eclipse"
        local full = Instance.new("Frame")
        full.Name = "Frame"
        full.Active = false
        full.BackgroundTransparency = 1
        full.Size = UDim2.fromScale(1, 1)
        full.Parent = sg
        sg.Parent = CoreGui

        plugin:Activate(true)
        local mouse = plugin:GetMouse()
        mouse.Button1Down:Connect(function()
            print("m_down", mouse.Target and mouse.Target.Name, math.floor(mouse.Hit.Position.Z))
        end)
        mouse.Move:Connect(function()
            print("m_move", math.floor(mouse.X), math.floor(mouse.Y))
        end)
        mouse.Button1Up:Connect(function()
            print("m_up")
        end)
        UIS.InputBegan:Connect(function(inp, gp)
            if inp.UserInputType == Enum.UserInputType.MouseButton1 then
                print("uis_down", gp, UIS:IsMouseButtonPressed(Enum.UserInputType.MouseButton1))
            end
        end)
        UIS.InputEnded:Connect(function(inp, gp)
            if inp.UserInputType == Enum.UserInputType.MouseButton1 then
                print("uis_up", gp, UIS:IsMouseButtonPressed(Enum.UserInputType.MouseButton1))
            end
        end)
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 2);
    assert!(h.active_plugin().is_some());
    assert!(h.active_plugin_exclusive_mouse());

    // Simulate viewport pointer over the 3D part with CoreGui non-Active overlay present.
    let active_mouse = h.active_mouse().expect("PluginMouse");
    h.tick_with_pre(&mut doc, 1.0 / 60.0, true, false, |rt| {
        if let Ok(mut w) = rustudio_engine::runtime::world(&rt.lua) {
            w.input.mouse_xy = [120.0, 80.0];
            w.input.mouse_ray = (glam::Vec3::new(0.0, 5.0, 10.0), glam::Vec3::NEG_Z);
            w.input.mouse_target = Some(part);
            w.input.mouse_hit = Some(rustudio_core::math::Xform {
                pos: glam::Vec3::new(0.0, 5.0, -4.0),
                rot: glam::Mat3::IDENTITY,
            });
        }
        crate::plugin_host::api::mouse::set_pointer_in_view(&rt.lua, true);
        rt.fire(active_mouse, "Move", vec![]);
        rt.fire(active_mouse, "Button1Down", vec![]);
        rt.dispatch();
        let s_begin = rt.lua.create_string("Begin").unwrap();
        let s_mb1 = rt.lua.create_string("MouseButton1").unwrap();
        let s_unk = rt.lua.create_string("Unknown").unwrap();
        rt.spawn_global(
            "__rs_input_event",
            vec![
                mlua::Value::String(s_begin),
                mlua::Value::String(s_mb1),
                mlua::Value::String(s_unk),
                mlua::Value::Number(120.0),
                mlua::Value::Number(80.0),
                mlua::Value::Number(0.0),
                mlua::Value::Number(0.0),
                mlua::Value::Number(0.0),
                mlua::Value::Boolean(false),
            ],
        );
        rt.dispatch();
    });
    h.tick_with_pre(&mut doc, 1.0 / 60.0, true, false, |rt| {
        rt.fire(active_mouse, "Button1Up", vec![]);
        rt.dispatch();
        let s_end = rt.lua.create_string("End").unwrap();
        let s_mb1 = rt.lua.create_string("MouseButton1").unwrap();
        let s_unk = rt.lua.create_string("Unknown").unwrap();
        rt.spawn_global(
            "__rs_input_event",
            vec![
                mlua::Value::String(s_end),
                mlua::Value::String(s_mb1),
                mlua::Value::String(s_unk),
                mlua::Value::Number(120.0),
                mlua::Value::Number(80.0),
                mlua::Value::Number(0.0),
                mlua::Value::Number(0.0),
                mlua::Value::Number(0.0),
                mlua::Value::Boolean(false),
            ],
        );
        rt.dispatch();
    });
    let o = out(&mut h);
    assert!(o.iter().any(|l| l == "m_move 120 80"), "{o:?}");
    assert!(o.iter().any(|l| l == "m_down RightArm -4"), "{o:?}");
    assert!(o.iter().any(|l| l == "uis_down false true"), "{o:?}");
    assert!(o.iter().any(|l| l == "m_up"), "{o:?}");
    assert!(o.iter().any(|l| l == "uis_up false false"), "{o:?}");
}

#[test]
fn handles_and_archandles_adornments_connect_and_fire_drag_events() {
    let mut doc = Document::new_place();
    let ws = doc.workspace().unwrap();
    let _part = doc.dom.insert(ws, InstanceBuilder::new("Part").with_name("Torso"));
    let mut h = PluginHost::default();
    h.load(src(
        "HandlePlugin",
        r#"
        local CoreGui = game:GetService("CoreGui")
        local torso = workspace:WaitForChild("Torso")
        local mh = Instance.new("Handles")
        mh.Adornee = torso
        mh.Parent = CoreGui
        mh.MouseButton1Down:Connect(function(face) print("h_down", tostring(face)) end)
        mh.MouseDrag:Connect(function(face, dist) print("h_drag", tostring(face), dist) end)
        mh.MouseButton1Up:Connect(function(face) print("h_up", tostring(face)) end)

        local ah = Instance.new("ArcHandles")
        ah.Adornee = torso
        ah.Parent = CoreGui
        ah.MouseDrag:Connect(function(axis, angle) print("a_drag", tostring(axis), angle) end)

        local cone = Instance.new("ConeHandleAdornment")
        cone.Adornee = torso
        cone.AlwaysOnTop = true
        cone.Parent = CoreGui
        print("ready", mh.Adornee == torso, ah.Adornee == torso, cone.Adornee == torso)
        "#,
    ))
    .unwrap();
    frames(&mut h, &mut doc, 2);
    let o = out(&mut h);
    assert!(o.iter().any(|l| l == "ready true true true"), "{o:?}");
}

#[test]
fn plugin_touch_hits_3d_target_allows_sky_and_locked_baseplate_look() {
    let ctx = egui::Context::default();
    let mut app = crate::app::RustudioApp::new_in(&ctx, None, Some(false), None, crate::app::Harness::interactive(), false);
    let ed = &mut app.ed;
    let ws = ed.game.doc.workspace().unwrap();
    // Baseplate (Locked = true) sits under the camera; unlocked RigPart sits in front of it.
    let _base = ed.game.doc.dom.insert(
        ws,
        InstanceBuilder::new("Part")
            .with_name("Baseplate")
            .with_property("Locked", true)
            .with_property("Size", rbx_dom_weak::types::Vector3::new(100.0, 2.0, 100.0))
            .with_property(
                "CFrame",
                rustudio_core::math::Xform { pos: glam::Vec3::new(0.0, -5.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe(),
            ),
    );
    let _rig = ed.game.doc.dom.insert(
        ws,
        InstanceBuilder::new("Part")
            .with_name("UpperTorso")
            .with_property("Locked", false)
            .with_property("Size", rbx_dom_weak::types::Vector3::new(4.0, 4.0, 4.0))
            .with_property(
                "CFrame",
                rustudio_core::math::Xform { pos: glam::Vec3::new(0.0, 2.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe(),
            ),
    );
    ed.game.cam.pos = glam::Vec3::new(0.0, 2.0, 14.0);
    ed.game.cam.focus = glam::Vec3::new(0.0, 2.0, 0.0);
    ed.game.cam.set_rotation(glam::Mat3::IDENTITY);
    ed.game.scene.sync(&mut ed.game.doc);

    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(800.0, 600.0));
    // Center of viewport hits unlocked UpperTorso -> 1-finger drag goes to plugin (Primary).
    assert!(ed.plugin_touch_hits_3d_target(rect, egui::Pos2::new(400.0, 300.0)));
    // Top-left sky hits nothing -> 1-finger drag orbits/looks camera (Mode::Look).
    assert!(!ed.plugin_touch_hits_3d_target(rect, egui::Pos2::new(40.0, 40.0)));
    // Bottom-left hits Locked Baseplate -> 1-finger drag orbits/looks camera (Mode::Look).
    assert!(!ed.plugin_touch_hits_3d_target(rect, egui::Pos2::new(100.0, 560.0)));
}

#[test]
fn eclipse_animator_rbxmx_loads_if_present() {
    let candidates = [
        "/working_dir/c_9011c79f826bdb1d/user_uploaded_files/ttl=63d/user_uploaded/Eclipse Animator-v1.0988.rbxmx",
        "/working_dir/c_b057670275c68050/user_uploaded_files/ttl=63d/user_uploaded/Eclipse Animator-v1.0988.rbxmx",
    ];
    let Some(path) = candidates.iter().map(std::path::PathBuf::from).find(|p| p.exists()) else {
        return;
    };
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(PluginSource::File(path)).expect("Eclipse Animator .rbxmx loads");
    frames(&mut h, &mut doc, 5);
    let logs = h.take_log();
    let errors: Vec<String> = logs
        .iter()
        .filter(|(lvl, _)| *lvl == crate::app::Level::Error)
        .map(|(_, t)| t.clone())
        .collect();
    assert!(errors.is_empty(), "Eclipse Animator startup errors: {errors:#?}");
    let g = ribbon(&h, &doc);
    assert!(!g.is_empty(), "Eclipse Animator should register a plugin toolbar");
}

#[test]
fn hidden_shortcut_textbox_suppresses_soft_keyboard_while_visible_textbox_allows_it() {
    let mut doc = Document::new_place();
    let core_gui = doc.dom.insert(doc.dom.root_ref(), InstanceBuilder::new("CoreGui").with_name("CoreGui"));
    let sg = doc.dom.insert(
        core_gui,
        InstanceBuilder::new("ScreenGui")
            .with_name("EclipseFocusSink")
            .with_property("Enabled", true),
    );
    // 1) Eclipse Animator's 1x1 fully transparent shortcut-capture TextBox.
    let sink = doc.dom.insert(
        sg,
        InstanceBuilder::new("TextBox")
            .with_name("Sink")
            .with_property("Visible", true)
            .with_property("BackgroundTransparency", 1.0f32)
            .with_property("TextTransparency", 1.0f32)
            .with_property(
                "Size",
                rbx_dom_weak::types::UDim2::new(
                    rbx_dom_weak::types::UDim::new(0.0, 1),
                    rbx_dom_weak::types::UDim::new(0.0, 1),
                ),
            ),
    );
    // 2) Explicitly hidden TextBox (Visible = false).
    let hidden = doc.dom.insert(
        sg,
        InstanceBuilder::new("TextBox")
            .with_name("HiddenInput")
            .with_property("Visible", false)
            .with_property("BackgroundTransparency", 0.0f32)
            .with_property("TextTransparency", 0.0f32),
    );
    // 3) Off-screen TextBox.
    let offscreen = doc.dom.insert(
        sg,
        InstanceBuilder::new("TextBox")
            .with_name("OffscreenInput")
            .with_property("Visible", true)
            .with_property("BackgroundTransparency", 0.0f32)
            .with_property("TextTransparency", 0.0f32),
    );
    // 4) Real visible, on-screen TextBox.
    let visible = doc.dom.insert(
        sg,
        InstanceBuilder::new("TextBox")
            .with_name("KeyframeInput")
            .with_property("Visible", true)
            .with_property("BackgroundTransparency", 0.0f32)
            .with_property("TextTransparency", 0.0f32),
    );

    let view_rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(800.0, 600.0));
    let mut gui = rustudio_engine::gui::Gui::default();
    gui.layout.insert(sink, rustudio_engine::gui::GuiBox { pos: [0.0, 0.0], size: [1.0, 1.0], ..Default::default() });
    gui.layout.insert(hidden, rustudio_engine::gui::GuiBox { pos: [10.0, 10.0], size: [120.0, 28.0], ..Default::default() });
    gui.layout.insert(offscreen, rustudio_engine::gui::GuiBox { pos: [-500.0, -500.0], size: [120.0, 28.0], ..Default::default() });
    gui.layout.insert(visible, rustudio_engine::gui::GuiBox { pos: [40.0, 40.0], size: [120.0, 28.0], ..Default::default() });

    gui.focus = Some(sink);
    assert!(!gui.focused_textbox_wants_soft_keyboard(&doc, Some(view_rect)), "1x1 transparent sink must not pop up soft keyboard");

    gui.focus = Some(hidden);
    assert!(!gui.focused_textbox_wants_soft_keyboard(&doc, Some(view_rect)), "Visible=false TextBox must not pop up soft keyboard");

    gui.focus = Some(offscreen);
    assert!(!gui.focused_textbox_wants_soft_keyboard(&doc, Some(view_rect)), "off-screen TextBox must not pop up soft keyboard");

    gui.focus = Some(visible);
    assert!(gui.focused_textbox_wants_soft_keyboard(&doc, Some(view_rect)), "visible on-screen TextBox must open soft keyboard");
}

#[test]
fn plugin_motor6d_c0_and_transform_pose_part1_and_children_in_edit_mode() {
    let mut doc = Document::new_place();
    let ws = doc.workspace().unwrap();
    let rig = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Dummy"));
    let torso = doc.dom.insert(
        rig,
        InstanceBuilder::new("Part")
            .with_name("Torso")
            .with_property("Anchored", true)
            .with_property(
                "CFrame",
                rustudio_core::math::Xform { pos: glam::Vec3::new(0.0, 3.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe(),
            ),
    );
    let right_arm = doc.dom.insert(
        rig,
        InstanceBuilder::new("Part")
            .with_name("Right Arm")
            .with_property("Anchored", false)
            .with_property(
                "CFrame",
                rustudio_core::math::Xform { pos: glam::Vec3::new(1.5, 3.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe(),
            ),
    );
    let sword = doc.dom.insert(
        rig,
        InstanceBuilder::new("Part")
            .with_name("Sword")
            .with_property("Anchored", false)
            .with_property(
                "CFrame",
                rustudio_core::math::Xform { pos: glam::Vec3::new(1.5, 2.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe(),
            ),
    );
    let _shoulder = doc.dom.insert(
        torso,
        InstanceBuilder::new("Motor6D")
            .with_name("Right Shoulder")
            .with_property("Part0", torso)
            .with_property("Part1", right_arm)
            .with_property(
                "C0",
                rustudio_core::math::Xform { pos: glam::Vec3::new(1.5, 0.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe(),
            )
            .with_property("C1", rbx_dom_weak::types::CFrame::identity()),
    );
    let _weld = doc.dom.insert(
        right_arm,
        InstanceBuilder::new("Weld")
            .with_name("SwordWeld")
            .with_property("Part0", right_arm)
            .with_property("Part1", sword)
            .with_property(
                "C0",
                rustudio_core::math::Xform { pos: glam::Vec3::new(0.0, -1.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe(),
            )
            .with_property("C1", rbx_dom_weak::types::CFrame::identity()),
    );

    let mut h = PluginHost::default();
    h.load(src(
        "EclipseGizmoDrag",
        r#"
        local shoulder = workspace.Dummy.Torso["Right Shoulder"]
        -- Step 1: Eclipse axisStatic:ProcessDrag writes Motor6D.C0 to move Right Arm up by +2.5 studs on Y.
        shoulder.C0 = CFrame.new(1.5, 2.5, 0)
        task.wait(0.05)
        -- Step 2: Eclipse rigPose / animation writes Motor6D.Transform to lift +1.0 stud more on Y.
        shoulder.Transform = CFrame.new(0, 1.0, 0)
        "#,
    ))
    .unwrap();

    // After tick 1: Motor6D.C0 = (1.5, 2.5, 0) -> Right Arm at (1.5, 5.5, 0), Sword at (1.5, 4.5, 0).
    frames(&mut h, &mut doc, 1);
    let arm_pos_1 = match doc.prop(right_arm, "CFrame") {
        Some(rbx_dom_weak::types::Variant::CFrame(cf)) => rustudio_core::math::v3(cf.position),
        other => panic!("unexpected Right Arm CFrame: {other:?}"),
    };
    let sword_pos_1 = match doc.prop(sword, "CFrame") {
        Some(rbx_dom_weak::types::Variant::CFrame(cf)) => rustudio_core::math::v3(cf.position),
        other => panic!("unexpected Sword CFrame: {other:?}"),
    };
    assert!((arm_pos_1 - glam::Vec3::new(1.5, 5.5, 0.0)).length() < 1e-3, "Right Arm did not follow Motor6D.C0: {arm_pos_1:?}");
    assert!((sword_pos_1 - glam::Vec3::new(1.5, 4.5, 0.0)).length() < 1e-3, "Welded child Sword did not follow Right Arm: {sword_pos_1:?}");

    // After 5 more ticks (> 0.05s): Motor6D.Transform = (0, 1.0, 0) -> Right Arm at (1.5, 6.5, 0), Sword at (1.5, 5.5, 0).
    frames(&mut h, &mut doc, 5);
    let arm_pos_2 = match doc.prop(right_arm, "CFrame") {
        Some(rbx_dom_weak::types::Variant::CFrame(cf)) => rustudio_core::math::v3(cf.position),
        other => panic!("unexpected Right Arm CFrame: {other:?}"),
    };
    let sword_pos_2 = match doc.prop(sword, "CFrame") {
        Some(rbx_dom_weak::types::Variant::CFrame(cf)) => rustudio_core::math::v3(cf.position),
        other => panic!("unexpected Sword CFrame: {other:?}"),
    };
    assert!((arm_pos_2 - glam::Vec3::new(1.5, 6.5, 0.0)).length() < 1e-3, "Right Arm did not follow Motor6D.Transform: {arm_pos_2:?}");
    assert!((sword_pos_2 - glam::Vec3::new(1.5, 5.5, 0.0)).length() < 1e-3, "Welded child Sword did not follow Transform: {sword_pos_2:?}");
}

#[test]
fn plugin_touch_hits_3d_target_detects_offset_cone_handle_adornment() {
    let ctx = egui::Context::default();
    let mut app = crate::app::RustudioApp::new_in(&ctx, None, Some(false), None, crate::app::Harness::interactive(), false);
    let ed = &mut app.ed;
    let ws = ed.game.doc.workspace().unwrap();
    let anchor = ed.game.doc.dom.insert(
        ws,
        InstanceBuilder::new("Part")
            .with_name("Anchor")
            .with_property("Locked", true)
            .with_property("Size", rbx_dom_weak::types::Vector3::new(0.2, 0.2, 0.2))
            .with_property("CFrame", rbx_dom_weak::types::CFrame::identity()),
    );
    // Offset ConeHandleAdornment sitting 4 studs above the anchor (simulating an Eclipse Y arrow).
    let _cone = ed.game.doc.dom.insert(
        anchor,
        InstanceBuilder::new("ConeHandleAdornment")
            .with_name("YArrow")
            .with_property("Adornee", anchor)
            .with_property("Visible", true)
            .with_property("Height", 1.5f32)
            .with_property("Radius", 0.3f32)
            .with_property(
                "CFrame",
                rustudio_core::math::Xform { pos: glam::Vec3::new(0.0, 4.0, 0.0), rot: glam::Mat3::IDENTITY }.to_cframe(),
            ),
    );
    ed.game.cam.pos = glam::Vec3::new(0.0, 2.0, 14.0);
    ed.game.cam.focus = glam::Vec3::new(0.0, 2.0, 0.0);
    ed.game.cam.set_rotation(glam::Mat3::IDENTITY);
    ed.game.scene.sync(&mut ed.game.doc);

    let rect = egui::Rect::from_min_size(egui::Pos2::ZERO, egui::Vec2::new(800.0, 600.0));
    let arrow_screen = ed.game.cam.project(rect, glam::Vec3::new(0.0, 4.0, 0.0)).expect("projected cone");
    assert!(
        ed.plugin_touch_hits_3d_target(rect, arrow_screen),
        "tapping offset ConeHandleAdornment must hit 3D plugin target (not camera orbit)"
    );
}

#[test]
fn atomic_settings_recover_from_corrupt_json_and_allow_toolbar_creation() {
    let tmp = std::env::temp_dir().join(format!("rs_plugin_corrupt_settings_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    let key = "777001";
    let settings_file = tmp
        .join(settings::user_id().to_string())
        .join("InstalledPlugins")
        .join(key)
        .join("settings.json");
    std::fs::create_dir_all(settings_file.parent().unwrap()).unwrap();
    // Simulate a sudden shutdown mid-write leaving truncated/corrupt JSON.
    std::fs::write(&settings_file, r#"{ "theme": "dark", "broken":"#).unwrap();

    // Point settings at our isolated temp directory.
    let prev = std::env::var_os("RUSTUDIO_PLUGIN_DATA");
    unsafe { std::env::set_var("RUSTUDIO_PLUGIN_DATA", &tmp) };
    let _ = settings::take_warnings();

    // Direct settings::get recovers gracefully and records a warning.
    assert_eq!(settings::get(key, "theme"), None);
    let warnings = settings::take_warnings();
    assert!(
        warnings.iter().any(|w| w.contains("corrupt")),
        "expected corrupt settings warning, got {warnings:?}"
    );

    // A cloud plugin reading/writing settings must still reach CreateToolbar/CreateButton
    // and replace the corrupt file atomically with valid JSON.
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    let plugin_file = tmp.join("Emitter2D.lua");
    std::fs::write(
        &plugin_file,
        r#"
            local prev = plugin:GetSetting("theme")
            plugin:SetSetting("theme", prev or "recovered")
            local tb = plugin:CreateToolbar("Emitter2D")
            tb:CreateButton("OpenEmitter2D", "Open Emitter2D", "", "Emitter2D")
        "#,
    )
    .unwrap();
    h.load(PluginSource::Cloud { asset_id: 777001, path: plugin_file }).unwrap();
    frames(&mut h, &mut doc, 2);

    let model = h.ui_model_for_edit(&doc);
    let btns: Vec<&str> = model
        .groups
        .iter()
        .filter(|g| g.name == "Emitter2D")
        .flat_map(|g| g.buttons.iter().map(|b| b.id.as_str()))
        .collect();
    assert_eq!(btns, vec!["OpenEmitter2D"], "plugin must still register its toolbar after corrupt settings");
    assert_eq!(settings::get(key, "theme"), Some(serde_json::Value::String("recovered".into())));

    // Verify no leftover temp files remain alongside settings.json.
    let leftovers: Vec<_> = std::fs::read_dir(settings_file.parent().unwrap())
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp."))
        .collect();
    assert!(leftovers.is_empty(), "atomic write must not leave temp files: {leftovers:?}");

    match prev {
        Some(v) => unsafe { std::env::set_var("RUSTUDIO_PLUGIN_DATA", v) },
        None => unsafe { std::env::remove_var("RUSTUDIO_PLUGIN_DATA") },
    }
    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn dynamic_load_reload_unload_updates_ribbon_buttons() {
    let tmp = std::env::temp_dir().join(format!("rs_plugin_dynamic_reload_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let file = tmp.join("DynamicTool.lua");
    std::fs::write(
        &file,
        r#"
            local tb = plugin:CreateToolbar("DynBar")
            tb:CreateButton("BtnV1", "Version 1", "", "V1")
        "#,
    )
    .unwrap();

    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    let id = h.load(PluginSource::File(file.clone())).unwrap();
    frames(&mut h, &mut doc, 1);

    let ids = |h: &PluginHost, doc: &Document| -> Vec<String> {
        h.ui_model_for_edit(doc)
            .groups
            .into_iter()
            .filter(|g| g.name == "DynBar")
            .flat_map(|g| g.buttons.into_iter().map(|b| b.id))
            .collect()
    };
    assert_eq!(ids(&h, &doc), vec!["BtnV1"]);

    // Update the plugin source on disk and dynamically reload without restarting Studio.
    std::fs::write(
        &file,
        r#"
            local tb = plugin:CreateToolbar("DynBar")
            tb:CreateButton("BtnV2", "Version 2", "", "V2")
        "#,
    )
    .unwrap();
    h.reload(id);
    frames(&mut h, &mut doc, 1);
    assert_eq!(ids(&h, &doc), vec!["BtnV2"], "reloading must replace old toolbar buttons dynamically");

    // Dynamically unload: toolbar buttons must vanish immediately.
    h.unload(id);
    frames(&mut h, &mut doc, 1);
    assert!(ids(&h, &doc).is_empty(), "unloading must remove plugin toolbar buttons immediately");

    let _ = std::fs::remove_dir_all(&tmp);
}

#[test]
fn task_spawn_and_defer_toolbar_registration_works_dynamically() {
    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(src(
        "AsyncToolbar",
        r#"
            task.defer(function()
                local tb = plugin:CreateToolbar("DeferredBar")
                local b = tb:CreateButton("DefBtn", "Deferred", "", "Def")
                b.Click:Connect(function() print("def_clicked") end)
            end)
            task.spawn(function()
                task.wait()
                local tb = plugin:CreateToolbar("SpawnedBar")
                local b = tb:CreateButton("SpBtn", "Spawned", "", "Sp")
                b.Click:Connect(function() print("spawn_clicked") end)
            end)
        "#,
    ))
    .unwrap();

    // Tick enough frames for task.defer and task.wait() inside task.spawn to complete.
    frames(&mut h, &mut doc, 3);
    let model = h.ui_model_for_edit(&doc);
    let groups: Vec<(String, Vec<String>)> = model
        .groups
        .iter()
        .map(|g| (g.name.clone(), g.buttons.iter().map(|b| b.id.clone()).collect()))
        .collect();
    assert!(
        groups.contains(&("DeferredBar".into(), vec!["DefBtn".into()])),
        "task.defer toolbar button missing: {groups:?}"
    );
    assert!(
        groups.contains(&("SpawnedBar".into(), vec!["SpBtn".into()])),
        "task.spawn yielded toolbar button missing: {groups:?}"
    );

    h.trigger(Trigger::Button("SpawnedBar".into(), "SpBtn".into()));
    frames(&mut h, &mut doc, 1);
    let out: Vec<String> = h.take_log().into_iter().map(|(_, s)| s).collect();
    assert!(out.iter().any(|l| l.contains("spawn_clicked")), "spawned button click did not fire: {out:?}");
}

#[test]
fn studio_service_is_plugin_installed_reports_loaded_cloud_plugins() {
    let tmp = std::env::temp_dir().join(format!("rs_plugin_is_installed_{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&tmp);
    std::fs::create_dir_all(&tmp).unwrap();
    let cloud_file = tmp.join("Emitter2D.lua");
    std::fs::write(&cloud_file, r#"plugin:CreateToolbar("Emitter2D"):CreateButton("Open", "tip", "", "Open")"#).unwrap();
    let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
    let root = dom.root_ref();
    dom.insert(
        root,
        InstanceBuilder::new("Script").with_name("Loader").with_property(
            "Source",
            r#"
                local ss = game:GetService("StudioService")
                print("cloud_installed", ss:IsPluginInstalled(884422))
                print("other_installed", ss:IsPluginInstalled(999999991))
            "#,
        ),
    );
    let builtin_file = tmp.join("ToolboxCheck.rbxm");
    let mut bytes = Vec::new();
    let kids = dom.root().children().to_vec();
    rbx_binary::to_writer(&mut bytes, &dom, &kids).unwrap();
    std::fs::write(&builtin_file, bytes).unwrap();

    let mut doc = Document::new_place();
    let mut h = PluginHost::default();
    h.load(PluginSource::Cloud { asset_id: 884422, path: cloud_file }).unwrap();
    h.load(PluginSource::BuiltIn(builtin_file)).unwrap();
    frames(&mut h, &mut doc, 1);
    let out: Vec<String> = h.take_log().into_iter().map(|(_, s)| s).collect();
    assert!(out.iter().any(|l| l.contains("cloud_installed true")), "expected IsPluginInstalled(884422) == true, got {out:?}");
    assert!(out.iter().any(|l| l.contains("other_installed false")), "expected IsPluginInstalled(999999991) == false, got {out:?}");

    let _ = std::fs::remove_dir_all(&tmp);
}
