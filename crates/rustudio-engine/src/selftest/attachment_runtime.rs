use crate::runtime::{RunMode, Runtime, World};
use rustudio_core::{doc::Document, log::Level};
use rbx_dom_weak::InstanceBuilder;
#[test]
fn attachment_luau_frames_and_axes() {
    let mut d = Document::new_place();
    let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
    let s = d.insert(sss, InstanceBuilder::new("Script").with_property("Source", r#"
        local p = Instance.new("Part", workspace)
        p.CFrame = CFrame.new(10,0,0) * CFrame.Angles(0,0,math.pi/2)
        local b = Instance.new("Bone", p)
        b.CFrame = CFrame.new(1,0,0)
        b.Transform = CFrame.new(0,1,0)
        local a = Instance.new("Attachment", b)
        a.CFrame = CFrame.new(1,0,0)
        assert((a.WorldPosition - Vector3.new(9,2,0)).Magnitude < .0001)
        assert((b.WorldPosition - Vector3.new(10,1,0)).Magnitude < .0001)
        assert((b.TransformedWorldCFrame.Position - Vector3.new(9,1,0)).Magnitude < .0001)
        assert((a.WorldAxis - Vector3.new(0,1,0)).Magnitude < .0001)
        assert((a.WorldSecondaryAxis - Vector3.new(-1,0,0)).Magnitude < .0001)
        assert(a:GetAxis() == Vector3.new(1,0,0))
        assert(a:GetSecondaryAxis() == Vector3.new(0,1,0))
        a.WorldPosition = Vector3.new(5,6,7)
        assert((a.WorldPosition - Vector3.new(5,6,7)).Magnitude < .0001)
        print("attachment frames passed")
    "#.to_string()));
    let rt = Runtime::new().unwrap();
    rt.enter(World::new(d, RunMode::Run));
    rt.bind_globals().unwrap();
    rt.run_script(s);
    for _ in 0..5 { rt.step(1.0/60.0); }
    let out = rt.leave().output;
    assert!(out.iter().all(|(level,_)| *level != Level::Error), "{out:?}");
    assert!(out.iter().any(|(_,s)| s.starts_with("attachment frames passed")), "{out:?}");
}

#[test]
fn bone_hierarchy_properties_and_methods() {
    use rustudio_core::doc::{Mark, Reader};

    let mut d = Document::new_place();
    let ws = d.find_child(d.dom.root_ref(), "Workspace").unwrap();
    let part = d.insert(ws, InstanceBuilder::new("Part").with_name("SkinnedMesh"));
    let bone1 = d.insert(part, InstanceBuilder::new("Bone").with_name("Bone1"));
    let bone2 = d.insert(bone1, InstanceBuilder::new("Bone").with_name("Bone2"));
    // Drain initial creation marks on Scene reader so we can verify Bone.Transform marks dirty.
    let _ = d.marks_for(Reader::Scene);

    let sss = d.find_child(d.dom.root_ref(), "ServerScriptService").unwrap();
    let s = d.insert(sss, InstanceBuilder::new("Script").with_property("Source", r#"
        local p = workspace:WaitForChild("SkinnedMesh")
        local b1 = p:WaitForChild("Bone1")
        local b2 = b1:WaitForChild("Bone2")

        assert(b1:IsA("Bone") == true, "Bone1 IsA Bone")
        assert(b1:IsA("Attachment") == true, "Bone1 IsA Attachment")
        assert(b2:IsA("Bone") == true, "Bone2 IsA Bone")
        assert(b2:IsA("Attachment") == true, "Bone2 IsA Attachment")

        -- Defaults
        assert((b1.Transform.Position - Vector3.zero).Magnitude < 1e-4, "Bone.Transform default pos")
        assert(b1.Visible == false, "Bone.Visible default false")
        b1.Visible = true
        assert(b1.Visible == true, "Bone.Visible writable")

        -- PropertyChangedSignal on Transform
        local tr_fired = 0
        b1:GetPropertyChangedSignal("Transform"):Connect(function()
            tr_fired += 1
        end)

        -- Multi-bone chain: BasePart -> Bone1 -> Bone2
        -- Part at (10, 0, 0), rotated +90 deg around Z: local +X -> world +Y, local +Y -> world -X, local +Z -> world +Z
        p.CFrame = CFrame.new(10, 0, 0) * CFrame.Angles(0, 0, math.pi / 2)
        b1.CFrame = CFrame.new(1, 0, 0)
        b1.Transform = CFrame.new(0, 2, 0)
        b2.CFrame = CFrame.new(0, 0, 3)
        b2.Transform = CFrame.new(4, 0, 0)

        assert(tr_fired == 1, "Transform changed signal fired once, got " .. tostring(tr_fired))
        assert((b1.Transform.Position - Vector3.new(0, 2, 0)).Magnitude < 1e-4, "Bone1.Transform readback")

        -- TransformedCFrame = CFrame * Transform
        assert((b1.TransformedCFrame.Position - Vector3.new(1, 2, 0)).Magnitude < 1e-4, "Bone1.TransformedCFrame")
        assert((b2.TransformedCFrame.Position - Vector3.new(4, 0, 3)).Magnitude < 1e-4, "Bone2.TransformedCFrame")

        -- WorldCFrame chains through parent Bone's CFrame * Transform (excluding own Transform)
        assert((b1.WorldCFrame.Position - Vector3.new(10, 1, 0)).Magnitude < 1e-4, "Bone1.WorldCFrame")
        assert((b1.WorldPosition - Vector3.new(10, 1, 0)).Magnitude < 1e-4, "Bone1.WorldPosition")
        assert((b1.TransformedWorldCFrame.Position - Vector3.new(8, 1, 0)).Magnitude < 1e-4, "Bone1.TransformedWorldCFrame")
        assert((b2.WorldCFrame.Position - Vector3.new(8, 1, 3)).Magnitude < 1e-4, "Bone2.WorldCFrame")
        assert((b2.WorldPosition - Vector3.new(8, 1, 3)).Magnitude < 1e-4, "Bone2.WorldPosition")
        assert((b2.TransformedWorldCFrame.Position - Vector3.new(8, 5, 3)).Magnitude < 1e-4, "Bone2.TransformedWorldCFrame")

        -- TransformedCFrame & TransformedWorldCFrame are read-only
        local ok1 = pcall(function() b1.TransformedCFrame = CFrame.new() end)
        local ok2 = pcall(function() b1.TransformedWorldCFrame = CFrame.new() end)
        assert(not ok1, "TransformedCFrame must be read-only")
        assert(not ok2, "TransformedWorldCFrame must be read-only")

        -- Rotation / WorldRotation / Orientation / Axis / SecondaryAxis & Attachment methods on Bone
        b2.Rotation = Vector3.new(0, 90, 0)
        assert((b2.Orientation - Vector3.new(0, 90, 0)).Magnitude < 1e-2, "Bone.Rotation write updates Orientation")
        assert((b2.Rotation - b2.Orientation).Magnitude < 1e-2, "Bone.Rotation matches Orientation")
        assert((b2.WorldRotation - b2.WorldOrientation).Magnitude < 1e-2, "Bone.WorldRotation matches WorldOrientation")

        b2:SetAxis(Vector3.new(0, 1, 0))
        assert((b2:GetAxis() - Vector3.new(0, 1, 0)).Magnitude < 1e-3, "Bone:SetAxis / GetAxis")
        assert((b2.Axis - Vector3.new(0, 1, 0)).Magnitude < 1e-3, "Bone.Axis")
        assert((b2.WorldAxis - Vector3.new(-1, 0, 0)).Magnitude < 1e-3, "Bone.WorldAxis")
        b2:SetSecondaryAxis(Vector3.new(0, 0, 1))
        assert((b2:GetSecondaryAxis() - Vector3.new(0, 0, 1)).Magnitude < 1e-3, "Bone:SetSecondaryAxis / GetSecondaryAxis")
        assert(type(b2:GetConstraints()) == "table", "Bone:GetConstraints returns table")

        print("bone hierarchy passed")
    "#.to_string()));

    let rt = Runtime::new().unwrap();
    rt.enter(World::new(d, RunMode::Run));
    rt.bind_globals().unwrap();
    rt.run_script(s);
    for _ in 0..5 { rt.step(1.0 / 60.0); }
    let mut world_out = rt.leave();
    let out = &world_out.output;
    assert!(out.iter().all(|(level, _)| *level != Level::Error), "{out:?}");
    assert!(out.iter().any(|(_, s)| s.starts_with("bone hierarchy passed")), "{out:?}");

    // Verify Bone.Transform marked dirty on Document for Scene skinning updates
    let doc = world_out.doc.as_mut().expect("doc");
    let marks = doc.marks_for(Reader::Scene);
    let has_b1_transform = match &marks {
        rustudio_core::doc::Marks::Some(list) => list.iter().any(|m| {
            matches!(m, Mark::Prop(r, name) if *r == bone1 && name.as_str() == "Transform")
        }),
        rustudio_core::doc::Marks::All => true,
    };
    let has_b2_transform = match &marks {
        rustudio_core::doc::Marks::Some(list) => list.iter().any(|m| {
            matches!(m, Mark::Prop(r, name) if *r == bone2 && name.as_str() == "Transform")
        }),
        rustudio_core::doc::Marks::All => true,
    };
    assert!(has_b1_transform, "Bone1.Transform must mark Document dirty for Scene");
    assert!(has_b2_transform, "Bone2.Transform must mark Document dirty for Scene");
}
