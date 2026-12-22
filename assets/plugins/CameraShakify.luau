-- Camera Shakify for RuStudio (v2.0 — Procedural 6-DOF Camera Shake Suite)
-- Complete 6-DOF Perlin/fBm procedural camera shake plugin with 10 built-in presets,
-- envelope damping, live RenderStepped viewport preview, RuANIMATOR track baking,
-- and one-click ReplicatedStorage.CameraShakify runtime ModuleScript export.
-- Compatible with RuStudio & Roblox Studio Plugin API.

local RunService = game:GetService("RunService")
local ReplicatedStorage = game:GetService("ReplicatedStorage")

-- Avoid duplicating toolbar/widget inside Playtest client/server DataModels
if RunService:IsRunning() and not RunService:IsEdit() then
	return
end

local toolbar = plugin:CreateToolbar("Camera Shakify")
local toggleBtn = toolbar:CreateButton(
	"CameraShakifyToggle",
	"Open procedural 6-DOF Camera Shakify panel",
	"rbxassetid://6031280882",
	"Camera Shakify"
)

local widgetInfo = DockWidgetPluginGuiInfo.new(
	Enum.InitialDockState.Float,
	false,
	false,
	340,
	540,
	270,
	360
)
local widget = plugin:CreateDockWidgetPluginGui("RuStudio_CameraShakify", widgetInfo)
widget.Title = "Camera Shakify"

-- ============================================================================
-- Deterministic 6-DOF Perlin / fBm Noise & Envelope Math
-- ============================================================================
local hasMathNoise = (type(math.noise) == "function")

local function hash1(n)
	local x = math.sin(n * 127.1 + 311.7) * 43758.5453123
	return (x - math.floor(x)) * 2.0 - 1.0
end

local function smoothstep(t)
	return t * t * (3.0 - 2.0 * t)
end

local function valueNoise1D(x)
	local i = math.floor(x)
	local f = smoothstep(x - i)
	return hash1(i) * (1.0 - f) + hash1(i + 1) * f
end

local function sampleNoise(t, axisOffset, seed)
	if hasMathNoise then
		-- 3-octave Perlin fractal noise via Luau math.noise
		local s = seed * 0.137 + axisOffset
		local n1 = math.noise(t, s, 0.37)
		local n2 = math.noise(t * 2.07 + 13.1, s + 7.3, 1.19) * 0.5
		local n3 = math.noise(t * 4.21 + 29.7, s + 19.9, 2.83) * 0.25
		return math.clamp(((n1 + n2 + n3) / 1.75) * 1.9, -1.0, 1.0)
	else
		local n1 = valueNoise1D(t + seed * 37.3 + axisOffset * 19.7)
		local n2 = valueNoise1D(t * 2.07 + seed * 53.1 + axisOffset * 31.3) * 0.5
		local n3 = valueNoise1D(t * 4.21 + seed * 71.9 + axisOffset * 47.1) * 0.25
		return math.clamp((n1 + n2 + n3) / 1.75, -1.0, 1.0)
	end
end

local function evaluateEnvelope(t, duration, fadeIn, fadeOut, mode)
	if duration <= 0 then
		return 0.0
	end
	if t < 0 or t > duration then
		return 0.0
	end

	local fi = math.max(0.0, fadeIn)
	local fo = math.max(0.0, fadeOut)
	if fi + fo > duration then
		local scale = duration / math.max(fi + fo, 1e-6)
		fi = fi * scale
		fo = fo * scale
	end

	local envIn = 1.0
	if fi > 1e-5 and t < fi then
		local u = math.clamp(t / fi, 0.0, 1.0)
		if mode == "Linear" then
			envIn = u
		elseif mode == "Punchy" then
			envIn = 1.0 - (1.0 - u) * (1.0 - u)
		elseif mode == "Sustained" then
			envIn = math.sqrt(u)
		else -- Smooth
			envIn = smoothstep(u)
		end
	end

	local envOut = 1.0
	local rem = duration - t
	if fo > 1e-5 and rem < fo then
		local v = math.clamp(1.0 - (rem / fo), 0.0, 1.0)
		if mode == "Linear" then
			envOut = 1.0 - v
		elseif mode == "Punchy" then
			envOut = math.pow(1.0 - v, 2.4)
		elseif mode == "Sustained" then
			envOut = 0.5 * (1.0 + math.cos(math.pi * v))
		else -- Smooth
			envOut = 1.0 - smoothstep(v)
		end
	end

	return math.clamp(envIn * envOut, 0.0, 1.0)
end

-- ============================================================================
-- 10 Built-in Presets
-- ============================================================================
local ENVELOPE_MODES = { "Smooth", "Linear", "Punchy", "Sustained" }
local FPS_OPTIONS = { 24, 30, 60 }

local PRESETS = {
	{
		name = "Explosion",
		magnitude = 4.5, roughness = 12.0,
		fadeIn = 0.05, fadeOut = 1.60, duration = 1.80,
		posX = 0.55, posY = 0.55, posZ = 0.35,
		rotPitch = 4.5, rotYaw = 4.0, rotRoll = 6.5,
		fovKick = 3.5, envelope = "Punchy",
	},
	{
		name = "Earthquake",
		magnitude = 2.6, roughness = 6.5,
		fadeIn = 0.80, fadeOut = 1.50, duration = 4.00,
		posX = 0.45, posY = 0.40, posZ = 0.25,
		rotPitch = 2.8, rotYaw = 2.5, rotRoll = 4.0,
		fovKick = 1.0, envelope = "Sustained",
	},
	{
		name = "Footstep",
		magnitude = 0.55, roughness = 5.5,
		fadeIn = 0.02, fadeOut = 0.18, duration = 0.25,
		posX = 0.05, posY = 0.14, posZ = 0.04,
		rotPitch = 0.9, rotYaw = 0.35, rotRoll = 0.65,
		fovKick = 0.0, envelope = "Punchy",
	},
	{
		name = "Sprint",
		magnitude = 1.15, roughness = 7.5,
		fadeIn = 0.15, fadeOut = 0.25, duration = 3.00,
		posX = 0.16, posY = 0.22, posZ = 0.08,
		rotPitch = 1.8, rotYaw = 1.2, rotRoll = 2.4,
		fovKick = 0.8, envelope = "Sustained",
	},
	{
		name = "Gun Recoil",
		magnitude = 2.2, roughness = 16.0,
		fadeIn = 0.01, fadeOut = 0.24, duration = 0.28,
		posX = 0.06, posY = 0.14, posZ = 0.22,
		rotPitch = 3.8, rotYaw = 1.4, rotRoll = 1.8,
		fovKick = 1.8, envelope = "Punchy",
	},
	{
		name = "Heavy Impact",
		magnitude = 3.4, roughness = 10.5,
		fadeIn = 0.03, fadeOut = 0.95, duration = 1.10,
		posX = 0.38, posY = 0.48, posZ = 0.22,
		rotPitch = 3.6, rotYaw = 2.8, rotRoll = 5.2,
		fovKick = 2.4, envelope = "Punchy",
	},
	{
		name = "Handheld",
		magnitude = 0.65, roughness = 1.6,
		fadeIn = 0.40, fadeOut = 0.40, duration = 4.00,
		posX = 0.10, posY = 0.12, posZ = 0.06,
		rotPitch = 1.2, rotYaw = 1.1, rotRoll = 1.5,
		fovKick = 0.0, envelope = "Smooth",
	},
	{
		name = "Breathing",
		magnitude = 0.35, roughness = 0.55,
		fadeIn = 0.60, fadeOut = 0.60, duration = 4.00,
		posX = 0.03, posY = 0.08, posZ = 0.02,
		rotPitch = 0.55, rotYaw = 0.25, rotRoll = 0.35,
		fovKick = 0.0, envelope = "Smooth",
	},
	{
		name = "Vehicle Rumble",
		magnitude = 0.85, roughness = 11.5,
		fadeIn = 0.25, fadeOut = 0.35, duration = 3.00,
		posX = 0.08, posY = 0.10, posZ = 0.06,
		rotPitch = 0.9, rotYaw = 0.7, rotRoll = 1.2,
		fovKick = 0.0, envelope = "Sustained",
	},
	{
		name = "Jump Land",
		magnitude = 1.9, roughness = 8.5,
		fadeIn = 0.02, fadeOut = 0.42, duration = 0.50,
		posX = 0.08, posY = 0.35, posZ = 0.06,
		rotPitch = 2.8, rotYaw = 0.7, rotRoll = 1.6,
		fovKick = 1.0, envelope = "Punchy",
	},
}

-- Active state (initialized to Explosion)
local state = {
	presetName = PRESETS[1].name,
	preview = false,
	magnitude = PRESETS[1].magnitude,
	roughness = PRESETS[1].roughness,
	fadeIn = PRESETS[1].fadeIn,
	fadeOut = PRESETS[1].fadeOut,
	duration = PRESETS[1].duration,
	posX = PRESETS[1].posX,
	posY = PRESETS[1].posY,
	posZ = PRESETS[1].posZ,
	rotPitch = PRESETS[1].rotPitch,
	rotYaw = PRESETS[1].rotYaw,
	rotRoll = PRESETS[1].rotRoll,
	fovKick = PRESETS[1].fovKick,
	envelope = PRESETS[1].envelope,
	seed = 1,
	bakeFps = 30,
}

local function evaluateShake(t)
	local env = evaluateEnvelope(t, state.duration, state.fadeIn, state.fadeOut, state.envelope)
	if env <= 0.0 then
		return CFrame.identity, 0.0
	end

	local st = t * state.roughness
	local s = state.seed
	local amp = state.magnitude * env

	local px = sampleNoise(st, 1.13, s) * state.posX * amp
	local py = sampleNoise(st, 2.71, s) * state.posY * amp
	local pz = sampleNoise(st, 4.39, s) * state.posZ * amp

	local rx = math.rad(sampleNoise(st, 6.17, s) * state.rotPitch * amp)
	local ry = math.rad(sampleNoise(st, 8.83, s) * state.rotYaw * amp)
	local rz = math.rad(sampleNoise(st, 11.41, s) * state.rotRoll * amp)

	local dfov = sampleNoise(st * 0.85, 15.29, s) * state.fovKick * env
	return CFrame.new(px, py, pz) * CFrame.Angles(rx, ry, rz), dfov
end

-- ============================================================================
-- Color Palette & UI Helpers
-- ============================================================================
local COL_BG         = Color3.fromRGB(22, 24, 30)
local COL_CARD       = Color3.fromRGB(32, 35, 44)
local COL_ROW        = Color3.fromRGB(40, 44, 55)
local COL_INPUT      = Color3.fromRGB(24, 27, 34)
local COL_BORDER     = Color3.fromRGB(54, 60, 74)
local COL_BTN        = Color3.fromRGB(50, 55, 68)
local COL_ACCENT     = Color3.fromRGB(46, 125, 232)
local COL_DANGER     = Color3.fromRGB(210, 68, 68)
local COL_SUCCESS    = Color3.fromRGB(42, 148, 92)
local COL_PURPLE     = Color3.fromRGB(116, 78, 210)
local COL_TEXT       = Color3.fromRGB(238, 241, 247)
local COL_TEXT_MUTED = Color3.fromRGB(152, 162, 182)
local COL_TEXT_INFO  = Color3.fromRGB(145, 205, 255)

local function addCorner(parent, radius)
	local c = Instance.new("UICorner")
	c.CornerRadius = UDim.new(0, radius or 6)
	c.Parent = parent
	return c
end

local function addStroke(parent, color, thickness)
	local s = Instance.new("UIStroke")
	s.Color = color or COL_BORDER
	s.Thickness = thickness or 1
	s.ApplyStrokeMode = Enum.ApplyStrokeMode.Border
	s.Parent = parent
	return s
end

-- Root ScrollingFrame (AutomaticCanvasSize = Y ensures zero clipping on Android)
local root = Instance.new("ScrollingFrame")
root.Name = "CameraShakifyRoot"
root.Size = UDim2.fromScale(1, 1)
root.CanvasSize = UDim2.new(0, 0, 0, 0)
root.AutomaticCanvasSize = Enum.AutomaticSize.Y
root.ScrollBarThickness = 6
root.BackgroundColor3 = COL_BG
root.BorderSizePixel = 0
root.Parent = widget

local rootPad = Instance.new("UIPadding")
rootPad.PaddingLeft = UDim.new(0, 10)
rootPad.PaddingRight = UDim.new(0, 10)
rootPad.PaddingTop = UDim.new(0, 10)
rootPad.PaddingBottom = UDim.new(0, 14)
rootPad.Parent = root

local rootList = Instance.new("UIListLayout")
rootList.Padding = UDim.new(0, 8)
rootList.SortOrder = Enum.SortOrder.LayoutOrder
rootList.Parent = root

local function makeCard(title, order)
	local card = Instance.new("Frame")
	card.Name = "Card_" .. tostring(order)
	card.Size = UDim2.new(1, 0, 0, 0)
	card.AutomaticSize = Enum.AutomaticSize.Y
	card.BackgroundColor3 = COL_CARD
	card.BorderSizePixel = 0
	card.LayoutOrder = order
	addCorner(card, 8)
	addStroke(card, COL_BORDER, 1)

	local pad = Instance.new("UIPadding")
	pad.PaddingLeft = UDim.new(0, 8)
	pad.PaddingRight = UDim.new(0, 8)
	pad.PaddingTop = UDim.new(0, 8)
	pad.PaddingBottom = UDim.new(0, 8)
	pad.Parent = card

	local list = Instance.new("UIListLayout")
	list.Padding = UDim.new(0, 6)
	list.SortOrder = Enum.SortOrder.LayoutOrder
	list.Parent = card

	if title and title ~= "" then
		local hdr = Instance.new("TextLabel")
		hdr.Size = UDim2.new(1, 0, 0, 16)
		hdr.BackgroundTransparency = 1
		hdr.TextColor3 = COL_TEXT_MUTED
		hdr.Font = Enum.Font.SourceSansBold
		hdr.TextSize = 12
		hdr.TextXAlignment = Enum.TextXAlignment.Left
		hdr.Text = title
		hdr.LayoutOrder = 0
		hdr.Parent = card
	end

	card.Parent = root
	return card
end

local function makeActionButton(parent, text, order, color, height, onClick)
	local b = Instance.new("TextButton")
	b.Size = UDim2.new(1, 0, 0, height or 34)
	b.BackgroundColor3 = color
	b.TextColor3 = Color3.fromRGB(248, 250, 252)
	b.Font = Enum.Font.SourceSansBold
	b.TextSize = 14
	b.Text = text
	b.AutoButtonColor = true
	b.BorderSizePixel = 0
	b.LayoutOrder = order
	addCorner(b, 6)
	b.MouseButton1Click:Connect(onClick)
	b.Parent = parent
	return b
end

-- ============================================================================
-- Section 1: Header & Status Banner
-- ============================================================================
local headerCard = makeCard(nil, 1)

local titleRow = Instance.new("Frame")
titleRow.Size = UDim2.new(1, 0, 0, 20)
titleRow.BackgroundTransparency = 1
titleRow.LayoutOrder = 1
titleRow.Parent = headerCard

local titleLbl = Instance.new("TextLabel")
titleLbl.Size = UDim2.new(0.58, 0, 1, 0)
titleLbl.BackgroundTransparency = 1
titleLbl.TextColor3 = COL_TEXT
titleLbl.Font = Enum.Font.SourceSansBold
titleLbl.TextSize = 15
titleLbl.TextXAlignment = Enum.TextXAlignment.Left
titleLbl.Text = "Camera Shakify 6-DOF"
titleLbl.Parent = titleRow

local presetBadge = Instance.new("TextLabel")
presetBadge.Size = UDim2.new(0.42, 0, 1, 0)
presetBadge.Position = UDim2.new(0.58, 0, 0, 0)
presetBadge.BackgroundTransparency = 1
presetBadge.TextColor3 = COL_TEXT_INFO
presetBadge.Font = Enum.Font.SourceSansSemibold
presetBadge.TextSize = 13
presetBadge.TextXAlignment = Enum.TextXAlignment.Right
presetBadge.Text = "Explosion"
presetBadge.Parent = titleRow

local statusLbl = Instance.new("TextLabel")
statusLbl.Size = UDim2.new(1, 0, 0, 30)
statusLbl.BackgroundTransparency = 1
statusLbl.TextColor3 = COL_TEXT_MUTED
statusLbl.Font = Enum.Font.SourceSans
statusLbl.TextSize = 12
statusLbl.TextWrapped = true
statusLbl.TextXAlignment = Enum.TextXAlignment.Left
statusLbl.TextYAlignment = Enum.TextYAlignment.Top
statusLbl.Text = "Pick a preset, tweak 6-DOF parameters, preview live, or bake to RuANIMATOR."
statusLbl.LayoutOrder = 2
statusLbl.Parent = headerCard

-- ============================================================================
-- Section 2: Live Viewport Camera Preview (RenderStepped, Zero Drift)
-- ============================================================================
local previewBtn
local lastOffset = CFrame.identity
local lastFovDelta = 0.0
local elapsed = 0.0
local renderConn = nil

local function restoreCameraOffset()
	local cam = workspace.CurrentCamera
	if cam then
		if lastOffset ~= CFrame.identity then
			cam.CFrame = cam.CFrame * lastOffset:Inverse()
		end
		if lastFovDelta ~= 0.0 then
			cam.FieldOfView = math.clamp(cam.FieldOfView - lastFovDelta, 1, 120)
		end
	end
	lastOffset = CFrame.identity
	lastFovDelta = 0.0
end

local function stopPreview(finishedNaturally)
	state.preview = false
	if renderConn then
		renderConn:Disconnect()
		renderConn = nil
	end
	restoreCameraOffset()
	if previewBtn then
		previewBtn.Text = "Preview Shake"
		previewBtn.BackgroundColor3 = COL_ACCENT
	end
	if finishedNaturally then
		statusLbl.Text = string.format("Preview finished (%.2fs). Camera restored cleanly.", state.duration)
	end
end

local function startPreview()
	stopPreview(false)
	local cam = workspace.CurrentCamera
	if not cam then
		statusLbl.Text = "No CurrentCamera found in Workspace."
		return
	end
	state.preview = true
	elapsed = 0.0
	previewBtn.Text = string.format("Stop Preview (0.00s / %.2fs)", state.duration)
	previewBtn.BackgroundColor3 = COL_DANGER
	statusLbl.Text = string.format("Previewing '%s' (%s envelope)...", state.presetName, state.envelope)

	renderConn = RunService.RenderStepped:Connect(function(dt)
		if not state.preview then
			return
		end
		local activeCam = workspace.CurrentCamera
		if not activeCam then
			stopPreview(false)
			return
		end

		-- Strip previous frame's shake offset before computing the next frame
		-- so user camera navigation still works and zero drift accumulates.
		restoreCameraOffset()

		elapsed = elapsed + math.clamp(dt, 0.0, 0.1)
		if elapsed >= state.duration then
			stopPreview(true)
			return
		end

		local off, dfov = evaluateShake(elapsed)
		activeCam.CFrame = activeCam.CFrame * off
		activeCam.FieldOfView = math.clamp(activeCam.FieldOfView + dfov, 1, 120)
		lastOffset = off
		lastFovDelta = dfov

		previewBtn.Text = string.format("Stop Preview (%.2fs / %.2fs)", elapsed, state.duration)
	end)
end

previewBtn = makeActionButton(root, "Preview Shake", 2, COL_ACCENT, 36, function()
	if state.preview then
		stopPreview(false)
		statusLbl.Text = "Preview stopped. Camera restored."
	else
		startPreview()
	end
end)

-- ============================================================================
-- Section 3: 10 Built-in Presets (2-Column 1-Tap Grid)
-- ============================================================================
local presetCard = makeCard("PRESETS (1-TAP APPLY)", 3)
local presetGridHost = Instance.new("Frame")
presetGridHost.Size = UDim2.new(1, 0, 0, 174)
presetGridHost.BackgroundTransparency = 1
presetGridHost.LayoutOrder = 1
presetGridHost.Parent = presetCard

local presetGrid = Instance.new("UIGridLayout")
presetGrid.CellSize = UDim2.new(0.5, -3, 0, 30)
presetGrid.CellPadding = UDim2.new(0, 6, 0, 6)
presetGrid.FillDirectionMaxCells = 2
presetGrid.SortOrder = Enum.SortOrder.LayoutOrder
presetGrid.Parent = presetGridHost

local presetButtons = {}
local inputFields = {}
local envelopeButtons = {}
local fpsButtons = {}

local function formatParamValue(key, val)
	if key == "seed" or key == "bakeFps" then
		return string.format("%d", math.floor(val + 0.5))
	end
	return string.format("%.2f", val)
end

local function refreshAllUI()
	presetBadge.Text = state.presetName
	for name, btn in pairs(presetButtons) do
		btn.BackgroundColor3 = (name == state.presetName) and COL_ACCENT or COL_BTN
	end
	for mode, btn in pairs(envelopeButtons) do
		btn.BackgroundColor3 = (mode == state.envelope) and COL_ACCENT or COL_BTN
	end
	for fpsVal, btn in pairs(fpsButtons) do
		btn.BackgroundColor3 = (fpsVal == state.bakeFps) and COL_ACCENT or COL_BTN
	end
	for key, tb in pairs(inputFields) do
		tb.Text = formatParamValue(key, state[key])
	end
end

local function applyPreset(p)
	state.presetName = p.name
	state.magnitude = p.magnitude
	state.roughness = p.roughness
	state.fadeIn = p.fadeIn
	state.fadeOut = p.fadeOut
	state.duration = p.duration
	state.posX = p.posX
	state.posY = p.posY
	state.posZ = p.posZ
	state.rotPitch = p.rotPitch
	state.rotYaw = p.rotYaw
	state.rotRoll = p.rotRoll
	state.fovKick = p.fovKick
	state.envelope = p.envelope
	refreshAllUI()
	statusLbl.Text = string.format("Applied preset '%s' (Mag %.2f, Dur %.2fs, %s).", p.name, p.magnitude, p.duration, p.envelope)
end

for idx, p in ipairs(PRESETS) do
	local pb = Instance.new("TextButton")
	pb.Name = "Preset_" .. p.name
	pb.BackgroundColor3 = (p.name == state.presetName) and COL_ACCENT or COL_BTN
	pb.TextColor3 = COL_TEXT
	pb.Font = Enum.Font.SourceSansSemibold
	pb.TextSize = 13
	pb.Text = p.name
	pb.AutoButtonColor = true
	pb.BorderSizePixel = 0
	pb.LayoutOrder = idx
	addCorner(pb, 6)
	pb.MouseButton1Click:Connect(function()
		applyPreset(p)
	end)
	pb.Parent = presetGridHost
	presetButtons[p.name] = pb
end

-- ============================================================================
-- Reusable Editable Stepper Row (Label + [-] + Direct TextBox + [+])
-- ============================================================================
local function addParamRow(parent, label, key, step, minV, maxV, order, isInt)
	local row = Instance.new("Frame")
	row.Name = "Param_" .. key
	row.Size = UDim2.new(1, 0, 0, 30)
	row.BackgroundColor3 = COL_ROW
	row.BorderSizePixel = 0
	row.LayoutOrder = order
	addCorner(row, 6)
	row.Parent = parent

	local lbl = Instance.new("TextLabel")
	lbl.Size = UDim2.new(1, -134, 1, 0)
	lbl.Position = UDim2.new(0, 8, 0, 0)
	lbl.BackgroundTransparency = 1
	lbl.TextColor3 = COL_TEXT
	lbl.Font = Enum.Font.SourceSansSemibold
	lbl.TextSize = 13
	lbl.TextXAlignment = Enum.TextXAlignment.Left
	lbl.Text = label
	lbl.Parent = row

	local minus = Instance.new("TextButton")
	minus.Size = UDim2.new(0, 28, 0, 24)
	minus.Position = UDim2.new(1, -124, 0, 3)
	minus.BackgroundColor3 = COL_BTN
	minus.TextColor3 = COL_TEXT
	minus.Font = Enum.Font.SourceSansBold
	minus.TextSize = 15
	minus.Text = "-"
	minus.BorderSizePixel = 0
	addCorner(minus, 5)
	minus.Parent = row

	local tb = Instance.new("TextBox")
	tb.Size = UDim2.new(0, 58, 0, 24)
	tb.Position = UDim2.new(1, -93, 0, 3)
	tb.BackgroundColor3 = COL_INPUT
	tb.TextColor3 = COL_TEXT
	tb.Font = Enum.Font.Code
	tb.TextSize = 13
	tb.TextXAlignment = Enum.TextXAlignment.Center
	tb.ClearTextOnFocus = false
	tb.BorderSizePixel = 0
	tb.Text = formatParamValue(key, state[key])
	addCorner(tb, 5)
	addStroke(tb, COL_BORDER, 1)
	tb.Parent = row
	inputFields[key] = tb

	local plus = Instance.new("TextButton")
	plus.Size = UDim2.new(0, 28, 0, 24)
	plus.Position = UDim2.new(1, -32, 0, 3)
	plus.BackgroundColor3 = COL_BTN
	plus.TextColor3 = COL_TEXT
	plus.Font = Enum.Font.SourceSansBold
	plus.TextSize = 15
	plus.Text = "+"
	plus.BorderSizePixel = 0
	addCorner(plus, 5)
	plus.Parent = row

	local function commitValue(rawVal)
		local v = math.clamp(rawVal, minV, maxV)
		if isInt then
			v = math.floor(v + 0.5)
		else
			v = math.floor(v * 100 + 0.5) / 100
		end
		state[key] = v
		tb.Text = formatParamValue(key, v)
	end

	minus.MouseButton1Click:Connect(function()
		commitValue(state[key] - step)
	end)

	plus.MouseButton1Click:Connect(function()
		commitValue(state[key] + step)
	end)

	tb.FocusLost:Connect(function()
		local parsed = tonumber(tb.Text)
		if parsed then
			commitValue(parsed)
		else
			tb.Text = formatParamValue(key, state[key])
		end
	end)
end

-- ============================================================================
-- Section 4: Core Shake Parameters
-- ============================================================================
local coreCard = makeCard("SHAKE PARAMETERS", 4)
addParamRow(coreCard, "Magnitude",    "magnitude", 0.25, 0.0, 20.0, 1, false)
addParamRow(coreCard, "Roughness",    "roughness", 0.50, 0.1, 30.0, 2, false)
addParamRow(coreCard, "Duration (s)", "duration",  0.25, 0.1, 30.0, 3, false)
addParamRow(coreCard, "Fade In (s)",  "fadeIn",    0.05, 0.0, 10.0, 4, false)
addParamRow(coreCard, "Fade Out (s)", "fadeOut",   0.10, 0.0, 10.0, 5, false)
addParamRow(coreCard, "FOV Kick (°)", "fovKick",   0.25, 0.0, 15.0, 6, false)

-- ============================================================================
-- Section 5: Damping / Envelope Selector
-- ============================================================================
local envCard = makeCard("DAMPING / ENVELOPE", 5)
local envRow = Instance.new("Frame")
envRow.Size = UDim2.new(1, 0, 0, 28)
envRow.BackgroundTransparency = 1
envRow.LayoutOrder = 1
envRow.Parent = envCard

local envGrid = Instance.new("UIGridLayout")
envGrid.CellSize = UDim2.new(0.25, -4, 0, 28)
envGrid.CellPadding = UDim2.new(0, 5, 0, 0)
envGrid.FillDirectionMaxCells = 4
envGrid.SortOrder = Enum.SortOrder.LayoutOrder
envGrid.Parent = envRow

for i, mode in ipairs(ENVELOPE_MODES) do
	local eb = Instance.new("TextButton")
	eb.Name = "Env_" .. mode
	eb.BackgroundColor3 = (mode == state.envelope) and COL_ACCENT or COL_BTN
	eb.TextColor3 = COL_TEXT
	eb.Font = Enum.Font.SourceSansSemibold
	eb.TextSize = 12
	eb.Text = mode
	eb.BorderSizePixel = 0
	eb.LayoutOrder = i
	addCorner(eb, 5)
	eb.MouseButton1Click:Connect(function()
		state.envelope = mode
		refreshAllUI()
		statusLbl.Text = "Envelope set to " .. mode .. "."
	end)
	eb.Parent = envRow
	envelopeButtons[mode] = eb
end

-- ============================================================================
-- Section 6: Position Influence (X, Y, Z Studs)
-- ============================================================================
local posCard = makeCard("POSITION INFLUENCE (STUDS)", 6)
addParamRow(posCard, "Pos X", "posX", 0.05, 0.0, 5.0, 1, false)
addParamRow(posCard, "Pos Y", "posY", 0.05, 0.0, 5.0, 2, false)
addParamRow(posCard, "Pos Z", "posZ", 0.05, 0.0, 5.0, 3, false)

-- ============================================================================
-- Section 7: Rotation Influence (Pitch, Yaw, Roll Degrees)
-- ============================================================================
local rotCard = makeCard("ROTATION INFLUENCE (DEGREES)", 7)
addParamRow(rotCard, "Pitch (X)", "rotPitch", 0.25, 0.0, 30.0, 1, false)
addParamRow(rotCard, "Yaw (Y)",   "rotYaw",   0.25, 0.0, 30.0, 2, false)
addParamRow(rotCard, "Roll (Z)",  "rotRoll",  0.25, 0.0, 30.0, 3, false)

-- ============================================================================
-- Section 8: Seed & Bake FPS
-- ============================================================================
local seedCard = makeCard("SEED & BAKE SETTINGS", 8)
addParamRow(seedCard, "Seed", "seed", 1, 1, 9999, 1, true)

makeActionButton(seedCard, "Randomize Seed", 2, COL_BTN, 28, function()
	local nextSeed = math.random(1, 9999)
	if nextSeed == state.seed then
		nextSeed = (nextSeed % 9999) + 1
	end
	state.seed = nextSeed
	refreshAllUI()
	statusLbl.Text = string.format("Randomized seed -> %d", state.seed)
end)

local fpsRow = Instance.new("Frame")
fpsRow.Size = UDim2.new(1, 0, 0, 28)
fpsRow.BackgroundTransparency = 1
fpsRow.LayoutOrder = 3
fpsRow.Parent = seedCard

local fpsLbl = Instance.new("TextLabel")
fpsLbl.Size = UDim2.new(0.36, 0, 1, 0)
fpsLbl.BackgroundTransparency = 1
fpsLbl.TextColor3 = COL_TEXT
fpsLbl.Font = Enum.Font.SourceSansSemibold
fpsLbl.TextSize = 13
fpsLbl.TextXAlignment = Enum.TextXAlignment.Left
fpsLbl.Text = "Bake FPS"
fpsLbl.Parent = fpsRow

local fpsBtnHost = Instance.new("Frame")
fpsBtnHost.Size = UDim2.new(0.64, 0, 1, 0)
fpsBtnHost.Position = UDim2.new(0.36, 0, 0, 0)
fpsBtnHost.BackgroundTransparency = 1
fpsBtnHost.Parent = fpsRow

local fpsGrid = Instance.new("UIGridLayout")
fpsGrid.CellSize = UDim2.new(0.333, -4, 0, 26)
fpsGrid.CellPadding = UDim2.new(0, 5, 0, 0)
fpsGrid.FillDirectionMaxCells = 3
fpsGrid.SortOrder = Enum.SortOrder.LayoutOrder
fpsGrid.Parent = fpsBtnHost

for i, fpsVal in ipairs(FPS_OPTIONS) do
	local fb = Instance.new("TextButton")
	fb.Name = "FPS_" .. tostring(fpsVal)
	fb.BackgroundColor3 = (fpsVal == state.bakeFps) and COL_ACCENT or COL_BTN
	fb.TextColor3 = COL_TEXT
	fb.Font = Enum.Font.SourceSansBold
	fb.TextSize = 12
	fb.Text = tostring(fpsVal) .. " FPS"
	fb.BorderSizePixel = 0
	fb.LayoutOrder = i
	addCorner(fb, 5)
	fb.MouseButton1Click:Connect(function()
		state.bakeFps = fpsVal
		refreshAllUI()
		statusLbl.Text = string.format("Bake FPS set to %d.", fpsVal)
	end)
	fb.Parent = fpsBtnHost
	fpsButtons[fpsVal] = fb
end

-- ============================================================================
-- Section 9: Bake to RuANIMATOR & Export Runtime ModuleScript
-- ============================================================================
local exportCard = makeCard("EXPORT & WORKFLOW", 9)

-- 1) Bake to ReplicatedStorage.CameraShakifyTrack (100% compatible with RuANIMATOR Import Shakify)
makeActionButton(exportCard, "Bake Track for RuANIMATOR", 1, COL_SUCCESS, 34, function()
	if state.preview then
		stopPreview(false)
	end
	local cam = workspace.CurrentCamera
	if not cam then
		statusLbl.Text = "No CurrentCamera found in Workspace."
		return
	end

	local baseCf = cam.CFrame
	local baseFov = cam.FieldOfView

	local existing = ReplicatedStorage:FindFirstChild("CameraShakifyTrack")
	if existing then
		existing:Destroy()
	end

	local folder = Instance.new("Folder")
	folder.Name = "CameraShakifyTrack"
	folder:SetAttribute("Preset", state.presetName)
	folder:SetAttribute("Duration", state.duration)
	folder:SetAttribute("FPS", state.bakeFps)
	folder:SetAttribute("Magnitude", state.magnitude)
	folder:SetAttribute("Roughness", state.roughness)
	folder:SetAttribute("Envelope", state.envelope)
	folder:SetAttribute("Seed", state.seed)
	folder.Parent = ReplicatedStorage

	local totalFrames = math.max(1, math.floor(state.duration * state.bakeFps + 0.5))
	for i = 0, totalFrames do
		local t = math.min(i / state.bakeFps, state.duration)
		local off, dfov = evaluateShake(t)
		local cfVal = Instance.new("CFrameValue")
		cfVal.Name = string.format("Frame_%04d", i)
		cfVal.Value = baseCf * off
		cfVal:SetAttribute("Time", t)
		cfVal:SetAttribute("FieldOfView", math.clamp(baseFov + dfov, 1, 120))
		cfVal.Parent = folder
	end

	statusLbl.Text = string.format(
		"Baked %d frames (%.2fs @ %d FPS) -> ReplicatedStorage.CameraShakifyTrack. Tap 'Import Shakify' in RuANIMATOR!",
		totalFrames + 1,
		state.duration,
		state.bakeFps
	)
end)

-- 2) Insert ready-to-use ReplicatedStorage.CameraShakify runtime ModuleScript
local function buildRuntimeModuleSource()
	local presetLines = {}
	for _, p in ipairs(PRESETS) do
		table.insert(presetLines, string.format(
			'\t["%s"] = { Magnitude = %.3f, Roughness = %.3f, FadeInTime = %.3f, FadeOutTime = %.3f, Duration = %.3f, PosInfluence = Vector3.new(%.3f, %.3f, %.3f), RotInfluence = Vector3.new(%.3f, %.3f, %.3f), FovKick = %.3f, Envelope = "%s" },',
			p.name,
			p.magnitude, p.roughness, p.fadeIn, p.fadeOut, p.duration,
			p.posX, p.posY, p.posZ,
			p.rotPitch, p.rotYaw, p.rotRoll,
			p.fovKick, p.envelope
		))
	end
	table.insert(presetLines, string.format(
		'\t["Current"] = { Magnitude = %.3f, Roughness = %.3f, FadeInTime = %.3f, FadeOutTime = %.3f, Duration = %.3f, PosInfluence = Vector3.new(%.3f, %.3f, %.3f), RotInfluence = Vector3.new(%.3f, %.3f, %.3f), FovKick = %.3f, Envelope = "%s", Seed = %d },',
		state.magnitude, state.roughness, state.fadeIn, state.fadeOut, state.duration,
		state.posX, state.posY, state.posZ,
		state.rotPitch, state.rotYaw, state.rotRoll,
		state.fovKick, state.envelope, math.floor(state.seed + 0.5)
	))

	local parts = {
		"-- CameraShakify Runtime Module (Generated by RuStudio Camera Shakify v2.0)",
		"-- Usage from any LocalScript:",
		'--   local CameraShakify = require(game.ReplicatedStorage:WaitForChild("CameraShakify"))',
		'--   CameraShakify.Shake("Explosion")',
		'--   CameraShakify.Shake("Gun Recoil", { Magnitude = 3.0 })',
		'--   CameraShakify.Shake({ Magnitude = 2, Roughness = 8, Duration = 1.2, FadeInTime = 0.05, FadeOutTime = 0.9 })',
		"",
		"local RunService = game:GetService(\"RunService\")",
		"",
		"local CameraShakify = {}",
		"CameraShakify.Presets = {",
		table.concat(presetLines, "\n"),
		"}",
		"",
		"local hasMathNoise = (type(math.noise) == \"function\")",
		"local function hash1(n)",
		"\tlocal x = math.sin(n * 127.1 + 311.7) * 43758.5453123",
		"\treturn (x - math.floor(x)) * 2.0 - 1.0",
		"end",
		"local function smoothstep(t) return t * t * (3.0 - 2.0 * t) end",
		"local function valueNoise1D(x)",
		"\tlocal i = math.floor(x)",
		"\tlocal f = smoothstep(x - i)",
		"\treturn hash1(i) * (1.0 - f) + hash1(i + 1) * f",
		"end",
		"local function sampleNoise(t, axisOffset, seed)",
		"\tif hasMathNoise then",
		"\t\tlocal s = seed * 0.137 + axisOffset",
		"\t\tlocal n1 = math.noise(t, s, 0.37)",
		"\t\tlocal n2 = math.noise(t * 2.07 + 13.1, s + 7.3, 1.19) * 0.5",
		"\t\tlocal n3 = math.noise(t * 4.21 + 29.7, s + 19.9, 2.83) * 0.25",
		"\t\treturn math.clamp(((n1 + n2 + n3) / 1.75) * 1.9, -1.0, 1.0)",
		"\telse",
		"\t\tlocal n1 = valueNoise1D(t + seed * 37.3 + axisOffset * 19.7)",
		"\t\tlocal n2 = valueNoise1D(t * 2.07 + seed * 53.1 + axisOffset * 31.3) * 0.5",
		"\t\tlocal n3 = valueNoise1D(t * 4.21 + seed * 71.9 + axisOffset * 47.1) * 0.25",
		"\t\treturn math.clamp((n1 + n2 + n3) / 1.75, -1.0, 1.0)",
		"\tend",
		"end",
		"",
		"local function evalEnvelope(t, duration, fadeIn, fadeOut, mode)",
		"\tif duration <= 0 or t < 0 or t > duration then return 0.0 end",
		"\tlocal fi = math.max(0.0, fadeIn)",
		"\tlocal fo = math.max(0.0, fadeOut)",
		"\tif fi + fo > duration then",
		"\t\tlocal sc = duration / math.max(fi + fo, 1e-6)",
		"\t\tfi *= sc; fo *= sc",
		"\tend",
		"\tlocal envIn = 1.0",
		"\tif fi > 1e-5 and t < fi then",
		"\t\tlocal u = math.clamp(t / fi, 0.0, 1.0)",
		"\t\tif mode == \"Linear\" then envIn = u",
		"\t\telseif mode == \"Punchy\" then envIn = 1.0 - (1.0 - u) * (1.0 - u)",
		"\t\telseif mode == \"Sustained\" then envIn = math.sqrt(u)",
		"\t\telse envIn = smoothstep(u) end",
		"\tend",
		"\tlocal envOut = 1.0",
		"\tlocal rem = duration - t",
		"\tif fo > 1e-5 and rem < fo then",
		"\t\tlocal v = math.clamp(1.0 - (rem / fo), 0.0, 1.0)",
		"\t\tif mode == \"Linear\" then envOut = 1.0 - v",
		"\t\telseif mode == \"Punchy\" then envOut = math.pow(1.0 - v, 2.4)",
		"\t\telseif mode == \"Sustained\" then envOut = 0.5 * (1.0 + math.cos(math.pi * v))",
		"\t\telse envOut = 1.0 - smoothstep(v) end",
		"\tend",
		"\treturn math.clamp(envIn * envOut, 0.0, 1.0)",
		"end",
		"",
		"local BIND_NAME = \"CameraShakify_Runtime\"",
		"local activeShakes = {}",
		"local bound = false",
		"local lastScriptableOffset = CFrame.identity",
		"local lastFovDelta = 0.0",
		"local nextSeedCounter = 1",
		"",
		"local function unbindIfIdle()",
		"\tif #activeShakes > 0 or not bound then return end",
		"\tlocal cam = workspace.CurrentCamera",
		"\tif cam then",
		"\t\tif cam.CameraType == Enum.CameraType.Scriptable and lastScriptableOffset ~= CFrame.identity then",
		"\t\t\tcam.CFrame = cam.CFrame * lastScriptableOffset:Inverse()",
		"\t\tend",
		"\t\tif lastFovDelta ~= 0.0 then",
		"\t\t\tcam.FieldOfView = math.clamp(cam.FieldOfView - lastFovDelta, 1, 120)",
		"\t\tend",
		"\tend",
		"\tlastScriptableOffset = CFrame.identity",
		"\tlastFovDelta = 0.0",
		"\tpcall(function() RunService:UnbindFromRenderStep(BIND_NAME) end)",
		"\tbound = false",
		"end",
		"",
		"local function stepShakes(dt)",
		"\tlocal cam = workspace.CurrentCamera",
		"\tif not cam then return end",
		"\tif cam.CameraType == Enum.CameraType.Scriptable and lastScriptableOffset ~= CFrame.identity then",
		"\t\tcam.CFrame = cam.CFrame * lastScriptableOffset:Inverse()",
		"\tend",
		"\tif lastFovDelta ~= 0.0 then",
		"\t\tcam.FieldOfView = math.clamp(cam.FieldOfView - lastFovDelta, 1, 120)",
		"\tend",
		"\tlastScriptableOffset = CFrame.identity",
		"\tlastFovDelta = 0.0",
		"",
		"\tlocal px, py, pz = 0, 0, 0",
		"\tlocal rx, ry, rz = 0, 0, 0",
		"\tlocal dfov = 0",
		"\tlocal dtClamped = math.clamp(dt, 0.0, 0.1)",
		"",
		"\tfor i = #activeShakes, 1, -1 do",
		"\t\tlocal sh = activeShakes[i]",
		"\t\tsh.elapsed += dtClamped",
		"\t\tif sh.stopped or sh.elapsed >= sh.Duration then",
		"\t\t\tsh.stopped = true",
		"\t\t\ttable.remove(activeShakes, i)",
		"\t\telse",
		"\t\t\tlocal env = evalEnvelope(sh.elapsed, sh.Duration, sh.FadeInTime, sh.FadeOutTime, sh.Envelope)",
		"\t\t\tif env > 0 then",
		"\t\t\t\tlocal st = sh.elapsed * sh.Roughness",
		"\t\t\t\tlocal s = sh.Seed",
		"\t\t\t\tlocal amp = sh.Magnitude * env",
		"\t\t\t\tpx += sampleNoise(st, 1.13, s) * sh.PosInfluence.X * amp",
		"\t\t\t\tpy += sampleNoise(st, 2.71, s) * sh.PosInfluence.Y * amp",
		"\t\t\t\tpz += sampleNoise(st, 4.39, s) * sh.PosInfluence.Z * amp",
		"\t\t\t\trx += math.rad(sampleNoise(st, 6.17, s) * sh.RotInfluence.X * amp)",
		"\t\t\t\try += math.rad(sampleNoise(st, 8.83, s) * sh.RotInfluence.Y * amp)",
		"\t\t\t\trz += math.rad(sampleNoise(st, 11.41, s) * sh.RotInfluence.Z * amp)",
		"\t\t\t\tdfov += sampleNoise(st * 0.85, 15.29, s) * sh.FovKick * env",
		"\t\t\tend",
		"\t\tend",
		"\tend",
		"",
		"\tif #activeShakes == 0 then",
		"\t\tunbindIfIdle()",
		"\t\treturn",
		"\tend",
		"",
		"\tlocal offset = CFrame.new(px, py, pz) * CFrame.Angles(rx, ry, rz)",
		"\tcam.CFrame = cam.CFrame * offset",
		"\tif dfov ~= 0 then",
		"\t\tcam.FieldOfView = math.clamp(cam.FieldOfView + dfov, 1, 120)",
		"\tend",
		"\tif cam.CameraType == Enum.CameraType.Scriptable then",
		"\t\tlastScriptableOffset = offset",
		"\tend",
		"\tlastFovDelta = dfov",
		"end",
		"",
		"function CameraShakify.Shake(presetOrConfig, overrides)",
		"\tlocal base",
		"\tif type(presetOrConfig) == \"string\" then",
		"\t\tbase = CameraShakify.Presets[presetOrConfig] or CameraShakify.Presets.Explosion",
		"\telseif type(presetOrConfig) == \"table\" then",
		"\t\tbase = presetOrConfig",
		"\telse",
		"\t\tbase = CameraShakify.Presets.Current or CameraShakify.Presets.Explosion",
		"\tend",
		"",
		"\tlocal ov = (type(overrides) == \"table\") and overrides or {}",
		"\tnextSeedCounter = (nextSeedCounter % 9999) + 1",
		"\tlocal inst = {",
		"\t\tMagnitude    = ov.Magnitude    or base.Magnitude    or 1.5,",
		"\t\tRoughness    = ov.Roughness    or base.Roughness    or 6.0,",
		"\t\tFadeInTime   = ov.FadeInTime   or base.FadeInTime   or 0.05,",
		"\t\tFadeOutTime  = ov.FadeOutTime  or base.FadeOutTime  or 0.60,",
		"\t\tDuration     = ov.Duration     or base.Duration     or 1.0,",
		"\t\tPosInfluence = ov.PosInfluence or base.PosInfluence or Vector3.new(0.2, 0.2, 0.1),",
		"\t\tRotInfluence = ov.RotInfluence or base.RotInfluence or Vector3.new(2.0, 2.0, 3.0),",
		"\t\tFovKick      = ov.FovKick      or base.FovKick      or 0.0,",
		"\t\tEnvelope     = ov.Envelope     or base.Envelope     or \"Smooth\",",
		"\t\tSeed         = ov.Seed         or base.Seed         or nextSeedCounter,",
		"\t\telapsed      = 0.0,",
		"\t\tstopped      = false,",
		"\t}",
		"",
		"\ttable.insert(activeShakes, inst)",
		"\tif not bound then",
		"\t\tbound = true",
		"\t\tRunService:BindToRenderStep(BIND_NAME, Enum.RenderPriority.Camera.Value + 1, stepShakes)",
		"\tend",
		"",
		"\treturn {",
		"\t\tStop = function()",
		"\t\t\tinst.stopped = true",
		"\t\tend,",
		"\t\tIsActive = function()",
		"\t\t\treturn not inst.stopped",
		"\t\tend,",
		"\t}",
		"end",
		"",
		"function CameraShakify.StopAll()",
		"\tfor _, sh in ipairs(activeShakes) do",
		"\t\tsh.stopped = true",
		"\tend",
		"\ttable.clear(activeShakes)",
		"\tunbindIfIdle()",
		"end",
		"",
		"return CameraShakify",
		"",
	}
	return table.concat(parts, "\n")
end

makeActionButton(exportCard, "Insert CameraShakify Module", 2, COL_PURPLE, 34, function()
	local existing = ReplicatedStorage:FindFirstChild("CameraShakify")
	if existing and existing:IsA("ModuleScript") then
		existing.Source = buildRuntimeModuleSource()
	else
		if existing then
			existing:Destroy()
		end
		local ms = Instance.new("ModuleScript")
		ms.Name = "CameraShakify"
		ms.Source = buildRuntimeModuleSource()
		ms.Parent = ReplicatedStorage
	end
	statusLbl.Text = 'Inserted ReplicatedStorage.CameraShakify! Call require(ReplicatedStorage.CameraShakify).Shake("' .. state.presetName .. '")'
end)

local usageHint = Instance.new("TextLabel")
usageHint.Size = UDim2.new(1, 0, 0, 28)
usageHint.BackgroundTransparency = 1
usageHint.TextColor3 = COL_TEXT_MUTED
usageHint.Font = Enum.Font.Code
usageHint.TextSize = 11
usageHint.TextWrapped = true
usageHint.TextXAlignment = Enum.TextXAlignment.Left
usageHint.Text = 'require(game.ReplicatedStorage.CameraShakify).Shake("Explosion")'
usageHint.LayoutOrder = 3
usageHint.Parent = exportCard

-- ============================================================================
-- Toolbar Toggle & Clean Unload Handling
-- ============================================================================
toggleBtn.Click:Connect(function()
	widget.Enabled = not widget.Enabled
	toggleBtn:SetActive(widget.Enabled)
	if not widget.Enabled and state.preview then
		stopPreview(false)
	end
end)

plugin.Unloading:Connect(function()
	stopPreview(false)
end)

refreshAllUI()
