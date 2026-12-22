-- Eclipse Animator tools for rustudio's MCP.
-- A port of VuxSussy/Eclipse-Animator-MCP (the Studio plugin's handlers plus enhance.js).
-- rustudio runs this in the edit DataModel (like the Command Bar); the Rust side appends
--   return Eclipse.call("<tool>", <args decoded from JSON>)
local HttpService = game:GetService("HttpService")
local KeyframeSequenceProvider = game:GetService("KeyframeSequenceProvider")

local Eclipse = {}
local handlers = {}

-- Keep in step with MAX_PREVIEW_SECONDS in eclipse.rs (the remote relay's HTTP limit).
local MAX_PREVIEW_SECONDS = 30

-- Allowed values for the enum-backed arguments.
local PRIORITIES = { "Core", "Idle", "Movement", "Action", "Action2", "Action3", "Action4" }
local EASING_STYLES = { "Linear", "Constant", "Elastic", "Cubic", "Bounce", "CubicV2" }
local EASING_DIRECTIONS = { "In", "Out", "InOut" }

local function round(n)
	return math.round(n * 1e4) / 1e4
end

-- Looks `value` (or `default` when nil) up in `enum`, with a clean error listing the allowed values.
local function enumItem(enum, value, default, label, allowed)
	local key = value
	if key == nil then
		key = default
	end
	assert(
		type(key) == "string" and table.find(allowed, key) ~= nil,
		label .. ": " .. tostring(key) .. " is not valid. Use one of: " .. table.concat(allowed, ", ")
	)
	return enum[key]
end

-- ---------------------------------------------------------------- rigs

local function isRig(m)
	return m:IsA("Model") and (m:FindFirstChildWhichIsA("Humanoid") or m:FindFirstChildWhichIsA("AnimationController")) ~= nil
end

local function findRig(name)
	assert(type(name) == "string" and name ~= "", "rig: the rig's full name from eclipse_list_rigs")
	local full, short = {}, {}
	for _, d in workspace:GetDescendants() do
		if isRig(d) then
			if d:GetFullName() == name then
				table.insert(full, d)
			elseif d.Name == name then
				table.insert(short, d)
			end
		end
	end
	local matches = #full > 0 and full or short
	if #matches == 1 then
		return matches[1]
	elseif #matches > 1 then
		local choices = {}
		for _, rig in matches do
			table.insert(choices, rig:GetFullName())
		end
		error("Several rigs are named " .. name .. ". Pass the full name: " .. table.concat(choices, ", "), 0)
	end
	error("rig not found: " .. name .. ". Call eclipse_list_rigs to see the rigs in Workspace.", 0)
end

-- A joint is a Motor6D, an AnimationConstraint or a Bone. All pose Part1 as Part0 * C0 * Transform * C1:Inverse().
local function asJoint(d)
	if d:IsA("Bone") and (d.Parent:IsA("BasePart") or d.Parent:IsA("Bone")) then
		return { inst = d, Name = d.Name, Part0 = d.Parent, Part1 = d, C0 = d.CFrame, C1 = CFrame.identity, bone = true }
	end
	if d:IsA("Motor6D") and d.Part0 and d.Part1 then
		return { inst = d, Name = d.Name, Part0 = d.Part0, Part1 = d.Part1, C0 = d.C0, C1 = d.C1 }
	end
	local a0, a1 = d:IsA("AnimationConstraint") and d.Attachment0, d:IsA("AnimationConstraint") and d.Attachment1
	if a0 and a1 and a0.Parent:IsA("BasePart") and a1.Parent:IsA("BasePart") then
		return { inst = d, Name = d.Name, Part0 = a0.Parent, Part1 = a1.Parent, C0 = a0.CFrame, C1 = a1.CFrame }
	end
end

-- root part and its joints, parents first
local function rigJoints(rig)
	local children, isChild = {}, {}
	for _, d in rig:GetDescendants() do
		local j = not d:FindFirstAncestor("AnimSaves") and not d:FindFirstAncestorWhichIsA("KeyframeSequence") and asJoint(d)
		if j then
			children[j.Part0] = children[j.Part0] or {}
			table.insert(children[j.Part0], j)
			isChild[j.Part1] = true
		end
	end
	local root = rig:FindFirstChild("HumanoidRootPart")
	if not (root and children[root]) then
		for part in children do
			if not isChild[part] then
				root = part
			end
		end
	end
	local order, queue, seen = {}, { root }, {}
	while #queue > 0 do
		local part = table.remove(queue, 1)
		for _, m in children[part] or {} do
			if not seen[m.Part1] then
				seen[m.Part1] = true
				table.insert(order, m)
				table.insert(queue, m.Part1)
			end
		end
	end
	return root, order
end

local function animSaves(rig)
	local folder = rig:FindFirstChild("AnimSaves")
	if not folder then
		folder = Instance.new("Folder")
		folder.Name = "AnimSaves"
		folder.Parent = rig
	end
	return folder
end

-- Roblox's Animation Editor keeps its saves in ServerStorage.RBX_ANIMSAVES.<ObjectValue -> rig>
local function editorSaves(rig)
	local list = {}
	local store = game:GetService("ServerStorage"):FindFirstChild("RBX_ANIMSAVES")
	for _, link in store and store:GetChildren() or {} do
		if link:IsA("ObjectValue") and link.Value == rig then
			for _, ks in link:GetChildren() do
				if ks:IsA("KeyframeSequence") then
					table.insert(list, ks)
				end
			end
		end
	end
	return list
end

-- AnimSaves first (what Eclipse Animator lists), then the model itself, then the Animation Editor's saves
local function rigSequences(rig)
	local list, seen = {}, {}
	local function add(s)
		if s:IsA("KeyframeSequence") and not seen[s.Name] then
			seen[s.Name] = true
			table.insert(list, s)
		end
	end
	local saves = rig:FindFirstChild("AnimSaves")
	for _, s in saves and saves:GetChildren() or {} do
		add(s)
	end
	for _, s in rig:GetChildren() do
		add(s)
	end
	for _, s in editorSaves(rig) do
		add(s)
	end
	return list
end

local function getSequence(rig, name)
	assert(type(name) == "string" and name ~= "", "name: the animation's name")
	for _, s in rigSequences(rig) do
		if s.Name == name then
			return s
		end
	end
	error("no animation named " .. name .. " on " .. rig.Name .. ". Call eclipse_list_rigs to see its animations.", 0)
end

-- ---------------------------------------------------------------- building and saving

-- frames: { { time, name?, markers?, poses = { [partName] = { cf, easing?, direction?, weight? } } } } -> KeyframeSequence
local function buildSequence(rig, name, loop, priority, frames)
	local parents = {}
	for _, m in select(2, rigJoints(rig)) do
		parents[m.Part1.Name] = m.Part0.Name
	end
	local seq = Instance.new("KeyframeSequence")
	seq.Name = name
	seq.Loop = loop == true
	seq.Priority = enumItem(Enum.AnimationPriority, priority, "Action", "priority", PRIORITIES)
	for _, frame in frames do
		local kf = Instance.new("Keyframe")
		kf.Time = frame.time
		if frame.name then
			kf.Name = frame.name
		end
		for _, entry in frame.markers or {} do
			local marker = Instance.new("KeyframeMarker")
			marker.Name = entry.name
			marker.Value = entry.value or ""
			kf:AddMarker(marker)
		end
		local made = {}
		local function poseFor(part)
			if not made[part] then
				local pose = Instance.new("Pose")
				pose.Name = part
				pose.Weight = 0 -- structural parent only, unless keyed below
				pose.Parent = parents[part] and poseFor(parents[part]) or kf
				made[part] = pose
			end
			return made[part]
		end
		for part, p in frame.poses do
			if not parents[part] then
				error("no joint drives part " .. part .. " in " .. rig.Name .. ". Use the part names from eclipse_list_rigs.", 0)
			end
			local pose = poseFor(part)
			pose.Weight = p.weight or 1
			pose.CFrame = p.cf
			pose.EasingStyle = enumItem(Enum.PoseEasingStyle, p.easing, "Linear", "easing (part " .. part .. ")", EASING_STYLES)
			pose.EasingDirection = enumItem(Enum.PoseEasingDirection, p.direction, "In", "direction (part " .. part .. ")", EASING_DIRECTIONS)
		end
		kf.Parent = seq
	end
	return seq
end

-- JSON keyframes ({ time, poses = { part = { pos, rot (degrees XYZ), easing, direction, weight } } }) -> build frames
local function framesFromJson(keyframes)
	assert(type(keyframes) == "table" and #keyframes > 0, "keyframes: a non-empty list")
	local frames = {}
	for _, k in keyframes do
		assert(type(k.time) == "number" and k.time >= 0, "keyframe time must be a non-negative number")
		local poses = {}
		for part, p in k.poses or {} do
			local pos, rot = p.pos or { 0, 0, 0 }, p.rot or { 0, 0, 0 }
			poses[part] = {
				cf = CFrame.new(pos[1], pos[2], pos[3]) * CFrame.fromEulerAnglesXYZ(math.rad(rot[1]), math.rad(rot[2]), math.rad(rot[3])),
				easing = p.easing,
				direction = p.direction,
				weight = p.weight,
			}
		end
		table.insert(frames, { time = k.time, name = k.name, markers = k.markers, poses = poses })
	end
	return frames
end

local function saveSequence(rig, seq, overwrite, batch)
	local name = seq.Name
	local saves = rig:FindFirstChild("AnimSaves")
	assert(not saves or saves:IsA("Folder"), "AnimSaves exists and is not a Folder")
	local replace = {}
	for _, existing in saves and saves:GetChildren() or {} do
		if existing.Name == name then
			assert(existing:IsA("KeyframeSequence"), "The name is used by a non-animation object in AnimSaves")
			table.insert(replace, existing)
		end
	end
	if overwrite ~= true then
		for _, existing in rigSequences(rig) do
			if existing.Name == name then
				seq:Destroy()
				local reason = "An animation named " .. name .. " already exists. Choose a new name or pass overwrite: true."
				if batch then
					return { skipped = name, reason = reason }
				end
				error(reason, 0)
			end
		end
	end
	seq.Parent = animSaves(rig)
	for _, old in replace do
		old.Parent = nil
	end
	return { saved = seq:GetFullName(), keyframes = #seq:GetKeyframes() }
end

-- ---------------------------------------------------------------- tools

function handlers.list_rigs()
	local rigs = {}
	for _, d in workspace:GetDescendants() do
		if isRig(d) then
			local parts, bones, anims = {}, {}, {}
			for _, m in select(2, rigJoints(d)) do
				table.insert(m.bone and bones or parts, m.Part1.Name)
			end
			table.sort(parts)
			for _, s in rigSequences(d) do
				table.insert(anims, s.Name)
			end
			local r6 = d:FindFirstChild("Torso") ~= nil and d:FindFirstChild("Left Arm") ~= nil and d:FindFirstChild("UpperTorso") == nil
			table.insert(rigs, { rig = d:GetFullName(), r6 = r6, parts = parts, bones = #bones > 0 and bones or nil, animations = anims })
		end
	end
	return rigs
end

function handlers.get_animation(args)
	local rig = findRig(args.rig)
	local seq = getSequence(rig, args.name)
	-- only parts and bones a joint drives (imported animations can carry extra root poses)
	local driven, ignored = {}, {}
	for _, m in select(2, rigJoints(rig)) do
		driven[m.Part1.Name] = true
	end
	local keyframes = {}
	for _, kf in seq:GetKeyframes() do
		local poses = {}
		local function walk(list)
			for _, p in list do
				if p.Weight > 0 and not driven[p.Name] then
					ignored[p.Name] = true
				elseif p.Weight > 0 then
					local rx, ry, rz = p.CFrame:ToEulerAnglesXYZ()
					local pos = p.CFrame.Position
					poses[p.Name] = {
						pos = { round(pos.X), round(pos.Y), round(pos.Z) },
						rot = { round(math.deg(rx)), round(math.deg(ry)), round(math.deg(rz)) },
						easing = p.EasingStyle.Name,
						direction = p.EasingDirection.Name,
						weight = p.Weight ~= 1 and p.Weight or nil,
					}
				end
				walk(p:GetSubPoses())
			end
		end
		walk(kf:GetPoses())
		local markers = {}
		for _, marker in kf:GetMarkers() do
			table.insert(markers, { name = marker.Name, value = marker.Value })
		end
		table.insert(keyframes, { time = kf.Time, name = kf.Name, poses = poses, markers = #markers > 0 and markers or nil })
	end
	table.sort(keyframes, function(a, b)
		return a.time < b.time
	end)
	local skipped = {}
	for name in ignored do
		table.insert(skipped, name)
	end
	return { rig = rig:GetFullName(), loop = seq.Loop, priority = seq.Priority.Name, keyframes = keyframes, ignored = #skipped > 0 and skipped or nil }
end

function handlers.save_animation(args)
	local rig = findRig(args.rig)
	assert(type(args.name) == "string" and args.name ~= "", "name: a string")
	local seq = buildSequence(rig, args.name, args.loop, args.priority, framesFromJson(args.keyframes))
	return saveSequence(rig, seq, args.overwrite)
end

-- ---- enhance (port of enhance.js)

local function scale3(v, k)
	return { v[1] * k, v[2] * k, v[3] * k }
end
local function lerp3(a, b, k)
	return { a[1] + (b[1] - a[1]) * k, a[2] + (b[2] - a[2]) * k, a[3] + (b[3] - a[3]) * k }
end
local function dist3(a, b)
	return math.sqrt((a[1] - b[1]) ^ 2 + (a[2] - b[2]) ^ 2 + (a[3] - b[3]) ^ 2)
end
-- past 180 degrees Roblox interpolates the short way round, so a pushed pose would swing backwards
local function clampRot(r)
	return { math.clamp(r[1], -175, 175), math.clamp(r[2], -175, 175), math.clamp(r[3], -175, 175) }
end

local function enhance(anim, o)
	local exaggerate = o.exaggerate or 1.15
	local ease = o.ease ~= false
	local overshoot = o.overshoot or 0.15
	local speed = o.speed or 1
	local fixLoop = o.fix_loop ~= false
	assert(speed > 0, "speed must be > 0")

	local tracks = {}
	for i, kf in anim.keyframes do
		for part, p in kf.poses do
			tracks[part] = tracks[part] or {}
			table.insert(tracks[part], {
				frameIndex = i, time = kf.time, pos = p.pos or { 0, 0, 0 }, rot = p.rot or { 0, 0, 0 },
				easing = p.easing or "Linear", direction = p.direction or "In", weight = p.weight,
			})
		end
	end
	for _, track in tracks do
		table.sort(track, function(a, b)
			return a.time < b.time
		end)
	end
	local finish = 0
	for _, kf in anim.keyframes do
		finish = math.max(finish, kf.time)
	end

	for part, track in tracks do
		local out = {}
		for _, k in track do
			local e = table.clone(k)
			e.pos = scale3(k.pos, exaggerate)
			e.rot = clampRot(scale3(k.rot, exaggerate))
			if ease and k.easing == "Linear" then
				e.easing, e.direction = "Cubic", "InOut"
			end
			table.insert(out, e)
		end

		if anim.loop and fixLoop and #out > 1 then
			local first, last = out[1], out[#out]
			if last.time < finish then
				local c = table.clone(first)
				c.time, c.frameIndex = finish, nil
				table.insert(out, c)
			else
				last.pos, last.rot, last.weight = first.pos, first.rot, first.weight
			end
		end

		if overshoot > 0 then
			local withSettle = {}
			for i, k in out do
				local prev, nxt = out[i - 1], out[i + 1]
				-- overshoot only moves of 15+ degrees that have room to settle before the next key
				local room = nxt and (nxt.time - k.time) / 2 or (anim.loop and 0 or 0.15)
				if not prev or room < 0.04 or dist3(prev.rot, k.rot) < 15 then
					table.insert(withSettle, k)
				else
					local settle = math.min(0.15, room)
					local a = table.clone(k)
					a.rot = clampRot(lerp3(prev.rot, k.rot, 1 + overshoot))
					a.pos = lerp3(prev.pos, k.pos, 1 + overshoot)
					a.easing, a.direction = "Cubic", "Out"
					table.insert(withSettle, a)
					local b = table.clone(k)
					b.time, b.frameIndex = round(k.time + settle), nil
					b.easing, b.direction = "Cubic", "InOut"
					table.insert(withSettle, b)
				end
			end
			out = withSettle
		end

		for _, k in out do
			k.time = k.time / speed
		end
		tracks[part] = out
	end

	-- back to keyframes
	local frames, byTime = {}, {}
	for i, f in anim.keyframes do
		local nf = { time = f.time / speed, name = f.name, markers = f.markers, poses = {} }
		frames[i] = nf
		byTime[nf.time] = nf
	end
	for part, track in tracks do
		for _, k in track do
			local pose = { pos = k.pos, rot = k.rot, easing = k.easing, direction = k.direction, weight = k.weight }
			if k.frameIndex then
				frames[k.frameIndex].poses[part] = pose
			else
				local fr = byTime[k.time]
				if not fr then
					fr = { time = k.time, poses = {} }
					byTime[k.time] = fr
					table.insert(frames, fr)
				end
				fr.poses[part] = pose
			end
		end
	end
	table.sort(frames, function(a, b)
		return a.time < b.time
	end)
	return frames
end

function handlers.enhance_animation(args)
	local rig = findRig(args.rig)
	local anim = handlers.get_animation({ rig = args.rig, name = args.name })
	local frames = enhance(anim, args)
	local seq = buildSequence(rig, args.new_name or (args.name .. " Enhanced"), anim.loop, anim.priority, framesFromJson(frames))
	return saveSequence(rig, seq, args.overwrite)
end

-- ---- preview: plays the clip in the viewport for `seconds`, then restores the pose

function handlers.preview_animation(args)
	local rig = findRig(args.rig)
	local seq = getSequence(rig, args.name)
	local seconds = math.clamp(args.seconds or 6, 1, MAX_PREVIEW_SECONDS)
	local controller = rig:FindFirstChildWhichIsA("Humanoid") or rig:FindFirstChildWhichIsA("AnimationController")
	local animator = controller:FindFirstChildWhichIsA("Animator")
	local temporary = false
	if not animator then
		animator = Instance.new("Animator")
		animator.Parent = controller
		temporary = true
	end
	local anim = Instance.new("Animation")
	anim.AnimationId = KeyframeSequenceProvider:RegisterKeyframeSequence(seq)
	local saved = {}
	for _, m in select(2, rigJoints(rig)) do
		saved[m.inst] = m.inst.Transform
	end
	pcall(function()
		game:GetService("Selection"):Set({ rig })
	end)
	local track
	local ok, message = pcall(function()
		track = animator:LoadAnimation(anim)
		track.Looped = true
		track:Play(0)
		local hold = args.at
		if hold then
			track:AdjustSpeed(0)
			track.TimePosition = math.clamp(hold, 0, math.max(track.Length, 0))
			animator:StepAnimations(0)
		end
		local left = seconds
		while left > 0 and rig.Parent do
			local dt = task.wait()
			animator:StepAnimations(hold and 0 or dt)
			left -= dt
		end
	end)
	if track then
		track:Stop(0)
		track:Destroy()
	end
	for joint, transform in saved do
		if joint:IsDescendantOf(rig) then
			joint.Transform = transform
		end
	end
	if temporary then
		animator:Destroy()
	end
	anim:Destroy()
	if not ok then
		error("Preview failed: " .. tostring(message), 0)
	end
	return { played = seq.Name, seconds = seconds, at = args.at, tip = "Look at the rig in the rustudio viewport." }
end

-- ---- import_pack: a bundle ID or an animation asset ID; only packs made for this rig's body type
-- (R15 -> R6 / custom-rig retargeting from the original isn't included)

function handlers.import_pack(args)
	local rig = findRig(args.rig)
	local id = tonumber(args.id)
	assert(id, "id: a Roblox bundle ID or an animation asset ID")
	local AssetService = game:GetService("AssetService")
	local InsertService = game:GetService("InsertService")
	local joints = {}
	for _, m in select(2, rigJoints(rig)) do
		joints[m.Part1.Name] = true
	end
	local list, results = {}, {}
	local packName = "Animation " .. id
	local ok, details = pcall(AssetService.GetBundleDetailsAsync, AssetService, id)
	if ok and type(details) == "table" then
		packName = details.Name or packName
		for _, item in details.Items or {} do
			if item.Type == "Asset" then
				local loaded, model = pcall(InsertService.LoadAsset, InsertService, item.Id)
				if loaded and model then
					local anims = {}
					for _, a in model:GetDescendants() do
						if a:IsA("Animation") then
							table.insert(anims, a)
						end
					end
					for i, a in anims do
						table.insert(list, { name = item.Name .. (#anims > 1 and " " .. i or ""), id = a.AnimationId })
					end
					model:Destroy()
				else
					table.insert(results, { failed = item.Name, error = tostring(model or "Roblox returned no asset model") })
				end
			end
		end
	else
		table.insert(list, { name = packName, id = "rbxassetid://" .. id })
	end
	assert(#list > 0 or #results > 0, "no animations found for " .. id)
	for _, a in list do
		local good, result = pcall(function()
			local raw = KeyframeSequenceProvider:GetKeyframeSequenceAsync(a.id)
			assert(raw, "Roblox returned no keyframe sequence")
			local seq = raw:Clone() -- the original is a shared cache entry
			assert(#seq:GetKeyframes() > 0, "Roblox returned an empty animation")
			for _, pose in seq:GetDescendants() do
				if pose:IsA("Pose") and pose.Weight > 0 and not joints[pose.Name] then
					seq:Destroy()
					error("made for another body type (e.g. an R15 pack on an R6 rig); retargeting isn't included here", 0)
				end
			end
			seq.Name = a.name
			return saveSequence(rig, seq, args.overwrite, true)
		end)
		table.insert(results, good and result or { failed = a.name, error = tostring(result) })
	end
	return { pack = packName, animations = results }
end

function Eclipse.call(name, args)
	local handler = handlers[name]
	assert(handler, "unknown Eclipse tool " .. tostring(name))
	return handler(args or {})
end
