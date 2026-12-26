-- Catalog character builder, part of the Tessel Studio plugin build.
--
-- The Catalog Character Builder plugin's character code (Core/Character),
-- with BodyColor, Gradient, Util and the part of Catalog it reads inlined,
-- so roblox-ts can copy it as one module. Only `CharacterBuilder.build`
-- (the end of the file) is new: it takes Tessel's options, reports each item,
-- and writes the recipe the model carries.

local HttpService = game:GetService("HttpService")

-- BodyColor --------------------------------------------------------------------

-- Body colours travel through saved state as plain {r, g, b} tables so they
-- survive JSON encoding; Color3 does not.

local BodyColor = {}

type Rgb = { r: number, g: number, b: number }

BodyColor.DEFAULT_BODY = { r = 180, g = 180, b = 180 } :: Rgb
BodyColor.DEFAULT_BACKGROUND = { r = 226, g = 228, b = 233 } :: Rgb

function BodyColor.normalize(value: any): Rgb
	if type(value) ~= "table" then
		return { r = BodyColor.DEFAULT_BODY.r, g = BodyColor.DEFAULT_BODY.g, b = BodyColor.DEFAULT_BODY.b }
	end

	local r = tonumber(value.r or value.R or value[1]) or BodyColor.DEFAULT_BODY.r
	local g = tonumber(value.g or value.G or value[2]) or BodyColor.DEFAULT_BODY.g
	local b = tonumber(value.b or value.B or value[3]) or BodyColor.DEFAULT_BODY.b

	return {
		r = math.clamp(math.floor(r + 0.5), 0, 255),
		g = math.clamp(math.floor(g + 0.5), 0, 255),
		b = math.clamp(math.floor(b + 0.5), 0, 255)
	}
end

function BodyColor.copy(value: any): Rgb
	local color = BodyColor.normalize(value)
	return { r = color.r, g = color.g, b = color.b }
end

function BodyColor.toColor3(value: any): Color3
	local color = BodyColor.normalize(value)
	return Color3.fromRGB(color.r, color.g, color.b)
end

function BodyColor.fromColor3(color: Color3): Rgb
	return {
		r = math.clamp(math.floor(color.R * 255 + 0.5), 0, 255),
		g = math.clamp(math.floor(color.G * 255 + 0.5), 0, 255),
		b = math.clamp(math.floor(color.B * 255 + 0.5), 0, 255)
	}
end

function BodyColor.equal(a: any, b: any): boolean
	local left = BodyColor.normalize(a)
	local right = BodyColor.normalize(b)

	return left.r == right.r and left.g == right.g and left.b == right.b
end

function BodyColor.describe(value: any): string
	local color = BodyColor.normalize(value)
	return color.r .. ", " .. color.g .. ", " .. color.b
end

-- Util -------------------------------------------------------------------------

-- Small helpers shared across Core and UI.

local Util = {}

function Util.guid(): string
	return HttpService:GenerateGUID(false)
end

function Util.copyArray<T>(array: { T }?): { T }
	local new = {}

	for index, value in ipairs(array or {}) do
		new[index] = value
	end

	return new
end

-- Pulls the first run of digits out of each entry and drops duplicates, so
-- "https://roblox.com/catalog/123/Hat" and "123" collapse to the same id.
function Util.validIds(list: { any }?): { number }
	local result = {}
	local used = {}

	for _, text in ipairs(list or {}) do
		local id = tonumber(tostring(text):match("%d+"))

		if id and not used[id] then
			used[id] = true
			table.insert(result, id)
		end
	end

	return result
end

function Util.plural(amount: number, singular: string, pluralWord: string?): string
	return amount .. " " .. (amount == 1 and singular or (pluralWord or singular .. "s"))
end

-- Gradient ---------------------------------------------------------------------

-- Body gradients.
--
-- A gradient is two colours and a direction down the rig: the "from" colour at
-- the head, the "to" colour at the feet. Roblox gives no per-vertex control on
-- avatar parts, so this is a stepped gradient -- each body part is painted with
-- the colour sampled at its own height on that axis.
--
-- Heights below are the visual centre of each part on a 0 (top of head) to 1
-- (soles) axis, eyeballed from an R15 rig and reused for R6 by collapsing the
-- limb segments back onto their single-part equivalents. They are the tuning
-- knob for how the gradient reads: a fully linear mapping puts too much of the
-- range in the legs, because the legs are most of the rig's height but the head
-- is what anybody looks at.


local Gradient = {}

type Stops = { from: Rgb, to: Rgb }

-- BodyColors only has six slots, so these drive the classic colour properties
-- and are the fallback for any part not named in `partHeight`.
local slotHeight = {
	Head = 0,
	Torso = 0.38,
	LeftArm = 0.44,
	RightArm = 0.44,
	LeftLeg = 0.82,
	RightLeg = 0.82
}

local partHeight = {
	Head = 0,

	Torso = 0.38,
	UpperTorso = 0.3,
	LowerTorso = 0.5,

	["Left Arm"] = 0.44,
	["Right Arm"] = 0.44,
	LeftUpperArm = 0.32,
	RightUpperArm = 0.32,
	LeftLowerArm = 0.46,
	RightLowerArm = 0.46,
	LeftHand = 0.57,
	RightHand = 0.57,

	["Left Leg"] = 0.82,
	["Right Leg"] = 0.82,
	LeftUpperLeg = 0.68,
	RightUpperLeg = 0.68,
	LeftLowerLeg = 0.85,
	RightLowerLeg = 0.85,
	LeftFoot = 0.97,
	RightFoot = 0.97
}

-- Starters, so the feature is not an empty list on first open. The user's own
-- gradients live in the store alongside these.
Gradient.presets = {
	{ name = "Sunset", from = { r = 252, g = 176, b = 69 }, to = { r = 224, g = 58, b = 118 } },
	{ name = "Ocean", from = { r = 126, g = 214, b = 223 }, to = { r = 40, g = 70, b = 156 } },
	{ name = "Toxic", from = { r = 214, g = 255, b = 120 }, to = { r = 22, g = 122, b = 88 } },
	{ name = "Ash", from = { r = 244, g = 244, b = 248 }, to = { r = 38, g = 38, b = 46 } }
}

function Gradient.normalize(value: any): Stops?
	if type(value) ~= "table" or type(value.from) ~= "table" or type(value.to) ~= "table" then
		return nil
	end

	return { from = BodyColor.copy(value.from), to = BodyColor.copy(value.to) }
end

function Gradient.copy(value: any): Stops?
	return Gradient.normalize(value)
end

function Gradient.equal(a: any, b: any): boolean
	local left = Gradient.normalize(a)
	local right = Gradient.normalize(b)

	if not left or not right then
		return left == nil and right == nil
	end

	return BodyColor.equal(left.from, right.from) and BodyColor.equal(left.to, right.to)
end

-- Straight sRGB interpolation, the same thing Color3:Lerp does, so a gradient
-- built here matches what the eyedropper reads back off the preview.
function Gradient.sample(value: any, t: number): Rgb
	local stops = Gradient.normalize(value)

	if not stops then
		return BodyColor.copy(nil)
	end

	local alpha = math.clamp(t, 0, 1)

	return {
		r = math.floor(stops.from.r + (stops.to.r - stops.from.r) * alpha + 0.5),
		g = math.floor(stops.from.g + (stops.to.g - stops.from.g) * alpha + 0.5),
		b = math.floor(stops.from.b + (stops.to.b - stops.from.b) * alpha + 0.5)
	}
end

function Gradient.colorAt(value: any, t: number): Color3
	return BodyColor.toColor3(Gradient.sample(value, t))
end

-- The six BodyColors properties, keyed by the prefix they use.
function Gradient.slotColors(value: any): { [string]: Color3 }
	local colors = {}

	for slot, height in pairs(slotHeight) do
		colors[slot] = Gradient.colorAt(value, height)
	end

	return colors
end

-- nil for anything that is not a body part, so callers can skip accessories
-- and props without a second lookup table.
function Gradient.partColor(value: any, partName: string): Color3?
	local height = partHeight[partName]

	if not height then
		return nil
	end

	return Gradient.colorAt(value, height)
end

function Gradient.describe(value: any): string
	local stops = Gradient.normalize(value)

	if not stops then
		return "No gradient"
	end

	return BodyColor.describe(stops.from) .. "  ->  " .. BodyColor.describe(stops.to)
end

-- Catalog ----------------------------------------------------------------------

local MarketplaceService = game:GetService("MarketplaceService")

local Catalog = {}

local assetTypeNames = {
	[2] = "T-Shirt",
	[8] = "Hat",
	[11] = "Shirt",
	[12] = "Pants",
	[17] = "Head",
	[18] = "Face",
	[19] = "Gear",
	[32] = "Package",
	[41] = "Hair",
	[42] = "Face Accessory",
	[43] = "Neck Accessory",
	[44] = "Shoulder Accessory",
	[45] = "Front Accessory",
	[46] = "Back Accessory",
	[47] = "Waist Accessory",
	[57] = "Ear Accessory",
	[58] = "Eye Accessory",
	[64] = "T-Shirt Accessory",
	[65] = "Shirt Accessory",
	[66] = "Pants Accessory",
	[67] = "Jacket",
	[68] = "Sweater",
	[69] = "Shorts",
	[70] = "Left Shoe",
	[71] = "Right Shoe",
	[72] = "Dress / Skirt"
}

local productCache = {}

function Catalog.assetInfo(id: number)
	if productCache[id] then
		return productCache[id]
	end

	local ok, info = pcall(function()
		return MarketplaceService:GetProductInfoAsync(id, Enum.InfoType.Asset)
	end)

	if ok and info then
		productCache[id] = info
		return info
	end

	return nil
end

function Catalog.categoryOf(info: any): string
	if not info then
		return "Unknown"
	end

	local assetTypeId = tonumber(info.AssetTypeId)

	if assetTypeId and assetTypeNames[assetTypeId] then
		return assetTypeNames[assetTypeId]
	end

	return "Asset"
end

-- Character --------------------------------------------------------------------

-- Character construction.
--
-- Moved out of the old single-file plugin unchanged in behaviour: the rules for
-- welding accessories, coping with R6 and layered clothing, and flattening a
-- rig into plain welded geometry were hard-won and are not worth rediscovering.
-- The only difference is that nothing here reads global plugin state any more --
-- every input arrives as an argument.

local Players = game:GetService("Players")
local AssetService = game:GetService("AssetService")
local AvatarEditorService = game:GetService("AvatarEditorService")

local Character = {}

local moveCharacterByRoot

local function loadAsset(id)
	local ok, asset = pcall(function()
		return AssetService:LoadAssetAsync(id)
	end)

	if ok and asset then
		return asset
	end

	return nil
end

local function destroyChildrenOfClass(parent, className)
	for _, child in ipairs(parent:GetChildren()) do
		if child:IsA(className) then
			child:Destroy()
		end
	end
end

local function hideCharacterName(character)
	local humanoid = character:FindFirstChildOfClass("Humanoid")

	if humanoid then
		pcall(function()
			humanoid.DisplayDistanceType = Enum.HumanoidDisplayDistanceType.None
			humanoid.HealthDisplayType = Enum.HumanoidHealthDisplayType.AlwaysOff
			humanoid.NameDisplayDistance = 0
			humanoid.HealthDisplayDistance = 0
			humanoid.DisplayName = ""
		end)
	end
end

local function cleanCharacterScripts(character)
	for _, object in ipairs(character:GetDescendants()) do
		if object:IsA("Script") or object:IsA("LocalScript") then
			object:Destroy()
		end
	end
end

local function setCharacterPhysics(character, anchored)
	for _, object in ipairs(character:GetDescendants()) do
		if object:IsA("BasePart") then
			object.Anchored = anchored
			object.CanCollide = false
			pcall(function()
				object.CanQuery = true
				object.CanTouch = false
			end)
		end
	end
end

local function getHumanoidRootPart(character)
	local rootPart = character:FindFirstChild("HumanoidRootPart")

	if rootPart and rootPart:IsA("BasePart") then
		return rootPart
	end

	return nil
end

local function setCharacterPrimaryPart(character)
	local rootPart = getHumanoidRootPart(character)

	if rootPart then
		pcall(function()
			rootPart.PivotOffset = CFrame.new()
		end)

		pcall(function()
			character.PrimaryPart = rootPart
		end)

		pcall(function()
			character.WorldPivot = rootPart.CFrame
		end)
	end

	return rootPart
end

local function forceModelPivotToRoot(character)
	local rootPart = getHumanoidRootPart(character)

	if rootPart then
		pcall(function()
			rootPart.PivotOffset = CFrame.new()
		end)

		local rootCFrame = rootPart.CFrame

		pcall(function()
			character.PrimaryPart = nil
		end)

		pcall(function()
			character.WorldPivot = rootCFrame
		end)

		pcall(function()
			character.PrimaryPart = rootPart
		end)
	end

	return rootPart
end

local function normalizeCharacterPivots(character)
	for _, object in ipairs(character:GetDescendants()) do
		if object:IsA("BasePart") then
			pcall(function()
				object.PivotOffset = CFrame.new()
			end)
		end
	end

	return forceModelPivotToRoot(character)
end

moveCharacterByRoot = function(character, rootCFrame)
	local rootPart = setCharacterPrimaryPart(character)

	if rootPart then
		local delta = rootCFrame * rootPart.CFrame:Inverse()

		for _, object in ipairs(character:GetDescendants()) do
			if object:IsA("BasePart") then
				pcall(function()
					object.CFrame = delta * object.CFrame
					object.PivotOffset = CFrame.new()
				end)
			end
		end

		pcall(function()
			rootPart.CFrame = rootCFrame
			rootPart.PivotOffset = CFrame.new()
			character.PrimaryPart = rootPart
			character.WorldPivot = rootPart.CFrame
		end)

		return true
	end

	pcall(function()
		character:PivotTo(rootCFrame)
	end)

	setCharacterPrimaryPart(character)
	return false
end

local function safeSetDescriptionProperty(description, propertyName, value)
	pcall(function()
		description[propertyName] = value
	end)
end

local function appendDescriptionId(description, propertyName, id)
	pcall(function()
		local idText = tostring(id)
		local current = tostring(description[propertyName] or "")

		if current == "" then
			description[propertyName] = idText
		elseif not string.find("," .. current .. ",", "," .. idText .. ",", 1, true) then
			description[propertyName] = current .. "," .. idText
		end
	end)
end

local function getAccessoryType(name)
	local ok, value = pcall(function()
		return Enum.AccessoryType[name]
	end)

	if ok then
		return value
	end

	return nil
end

local clothingPropertyByAssetTypeId = {
	[2] = "GraphicTShirt",
	[11] = "Shirt",
	[12] = "Pants",
	[18] = "Face"
}

local bodyPropertyByAssetTypeId = {
	[17] = "Head",
	[27] = "Torso",
	[28] = "RightArm",
	[29] = "LeftArm",
	[30] = "LeftLeg",
	[31] = "RightLeg",
	[79] = "Head"
}

local accessoryDataByAssetTypeId = {
	[8] = { enumName = "Hat", propertyName = "HatAccessory", layered = false },
	[41] = { enumName = "Hair", propertyName = "HairAccessory", layered = false },
	[42] = { enumName = "Face", propertyName = "FaceAccessory", layered = false },
	[43] = { enumName = "Neck", propertyName = "NeckAccessory", layered = false },
	[44] = { enumName = "Shoulder", propertyName = "ShouldersAccessory", layered = false },
	[45] = { enumName = "Front", propertyName = "FrontAccessory", layered = false },
	[46] = { enumName = "Back", propertyName = "BackAccessory", layered = false },
	[47] = { enumName = "Waist", propertyName = "WaistAccessory", layered = false },
	[57] = { enumName = "Face", propertyName = "FaceAccessory", layered = false },
	[58] = { enumName = "Face", propertyName = "FaceAccessory", layered = false },
	[64] = { enumName = "TShirt", propertyName = "TShirtAccessory", layered = true },
	[65] = { enumName = "Shirt", propertyName = "ShirtAccessory", layered = true },
	[66] = { enumName = "Pants", propertyName = "PantsAccessory", layered = true },
	[67] = { enumName = "Jacket", propertyName = "JacketAccessory", layered = true },
	[68] = { enumName = "Sweater", propertyName = "SweaterAccessory", layered = true },
	[69] = { enumName = "Shorts", propertyName = "ShortsAccessory", layered = true },
	[70] = { enumName = "LeftShoe", propertyName = "LeftShoeAccessory", layered = true },
	[71] = { enumName = "RightShoe", propertyName = "RightShoeAccessory", layered = true },
	[72] = { enumName = "DressSkirt", propertyName = "DressSkirtAccessory", layered = true },
	[76] = { enumName = "Eyebrow", propertyName = "EyebrowAccessory", layered = true },
	[77] = { enumName = "Eyelash", propertyName = "EyelashAccessory", layered = true }
}

local function isLayeredAssetTypeId(assetTypeId)
	local accessoryData = accessoryDataByAssetTypeId[assetTypeId]
	return accessoryData ~= nil and accessoryData.layered == true
end

local function getBundleAssetIds(bundleId)
	local assetIds = {}
	local ok, details = pcall(function()
		return AvatarEditorService:GetBundleDetailsAsync(bundleId)
	end)

	if not ok or type(details) ~= "table" or type(details.Items) ~= "table" then
		return assetIds
	end

	for _, item in ipairs(details.Items) do
		local itemId = tonumber(item.Id or item.id)
		local itemType = tostring(item.Type or item.type or "")

		if itemId and (itemType == "Asset" or itemType == "Enum.AvatarItemType.Asset" or itemType == "") then
			table.insert(assetIds, itemId)
		end
	end

	return assetIds
end

-- Body parts a bundle holds, beside the types assetTypeNames names.
local bodyPartTypes = { [27] = true, [28] = true, [29] = true, [30] = true, [31] = true, [79] = true }

-- An asset someone wears. Bundle ids are numbered apart from asset ids, so a
-- bundle's id can also name an old asset of another kind (a decal, a place):
-- that one is read as the bundle.
local function isWearable(info)
	local assetTypeId = tonumber(info.AssetTypeId)
	return assetTypeId ~= nil and (assetTypeNames[assetTypeId] ~= nil or bodyPartTypes[assetTypeId] == true)
end

local function expandIdsForBuild(idList)
	local expanded = {}
	local used = {}

	local function add(id)
		if id and not used[id] then
			used[id] = true
			table.insert(expanded, id)
		end
	end

	for _, id in ipairs(Util.validIds(idList)) do
		local info = Catalog.assetInfo(id)

		if info and isWearable(info) then
			add(id)
		else
			local bundleAssetIds = getBundleAssetIds(id)

			if #bundleAssetIds > 0 then
				for _, bundleAssetId in ipairs(bundleAssetIds) do
					add(bundleAssetId)
				end
			else
				add(id)
			end
		end
	end

	return expanded
end

local function addAccessoryDescription(accessories, id, accessoryData)
	local accessoryType = getAccessoryType(accessoryData.enumName)

	if not accessoryType then
		return
	end

	table.insert(accessories, {
		AssetId = id,
		AccessoryType = accessoryType,
		IsLayered = accessoryData.layered == true,
		Order = #accessories + 1,
		Puffiness = 1
	})
end

local function applyAssetIdToDescription(description, id, info, accessories, handledIds, rigTypeText)
	local assetTypeId = tonumber(info and info.AssetTypeId)

	if not assetTypeId then
		return false
	end

	local clothingProperty = clothingPropertyByAssetTypeId[assetTypeId]

	if clothingProperty then
		safeSetDescriptionProperty(description, clothingProperty, id)
		handledIds[id] = true
		return true
	end

	local bodyProperty = bodyPropertyByAssetTypeId[assetTypeId]

	if bodyProperty then
		safeSetDescriptionProperty(description, bodyProperty, id)
		handledIds[id] = true
		return true
	end

	local accessoryData = accessoryDataByAssetTypeId[assetTypeId]

	if accessoryData then
		if accessoryData.layered then
			if rigTypeText == "R6" then
				return false
			end

			appendDescriptionId(description, accessoryData.propertyName, id)
			addAccessoryDescription(accessories, id, accessoryData)
			handledIds[id] = true

			return true
		end

		return false
	end

	return false
end

local function createDescriptionFromIds(idList, rigTypeText)
	local description = Instance.new("HumanoidDescription")
	safeSetDescriptionProperty(description, "BodyTypeScale", 0)
	safeSetDescriptionProperty(description, "ProportionScale", 0)
	local accessories = {}
	local handledIds = {}
	local expandedIds = expandIdsForBuild(idList)

	for _, id in ipairs(expandedIds) do
		applyAssetIdToDescription(description, id, Catalog.assetInfo(id), accessories, handledIds, rigTypeText)
	end

	if #accessories > 0 then
		pcall(function()
			description:SetAccessories(accessories, true)
		end)
	end

	return description, handledIds, expandedIds
end

local function cleanAccessoryPhysics(accessory)
	for _, object in ipairs(accessory:GetDescendants()) do
		if object:IsA("BasePart") then
			object.Anchored = false
			object.CanCollide = false
			object.Massless = true
		end
	end
end

local function getAccessoryHandle(accessory)
	local handle = accessory:FindFirstChild("Handle")

	if handle and handle:IsA("BasePart") then
		return handle
	end

	for _, object in ipairs(accessory:GetDescendants()) do
		if object:IsA("BasePart") then
			return object
		end
	end

	return nil
end

local layeredAccessoryTypeNames = {
	TShirt = true,
	Shirt = true,
	Pants = true,
	Jacket = true,
	Sweater = true,
	Shorts = true,
	LeftShoe = true,
	RightShoe = true,
	DressSkirt = true,
	Eyebrow = true,
	Eyelash = true
}

local function isLayeredAccessory(accessory)
	for _, object in ipairs(accessory:GetDescendants()) do
		if object:IsA("WrapLayer") then
			return true
		end
	end

	local ok, accessoryType = pcall(function()
		return accessory.AccessoryType
	end)

	if ok and accessoryType and layeredAccessoryTypeNames[accessoryType.Name] then
		return true
	end

	return false
end

local function attachLayeredAccessoryToCharacter(accessory, character)
	local humanoid = character:FindFirstChildOfClass("Humanoid")

	if not humanoid then
		return false
	end

	cleanAccessoryPhysics(accessory)

	local ok = pcall(function()
		humanoid:AddAccessory(accessory)
	end)

	if ok then
		if accessory.Parent ~= character then
			accessory.Parent = character
		end

		cleanAccessoryPhysics(accessory)

		pcall(function()
			humanoid:BuildRigFromAttachments()
		end)

		return true
	end

	return false
end

local function getCharacterRigType(character)
	local humanoid = character:FindFirstChildOfClass("Humanoid")

	if not humanoid then
		return nil
	end

	local ok, rigType = pcall(function()
		return humanoid.RigType
	end)

	if ok then
		return rigType
	end

	return nil
end

local function getLargestAccessoryPart(accessory)
	local bestPart = nil
	local bestVolume = -1
	local fallbackPart = nil

	for _, object in ipairs(accessory:GetDescendants()) do
		if object:IsA("BasePart") then
			fallbackPart = fallbackPart or object

			local volume = object.Size.X * object.Size.Y * object.Size.Z
			local visible = object.Transparency < 0.98

			if visible and volume > bestVolume then
				bestVolume = volume
				bestPart = object
			end
		end
	end

	return bestPart or fallbackPart
end

local function scaleAccessoryAroundPivot(accessory, pivot, scale)
	if math.abs(scale - 1) < 0.01 then
		return
	end

	for _, object in ipairs(accessory:GetDescendants()) do
		if object:IsA("BasePart") then
			local relative = pivot:ToObjectSpace(object.CFrame)
			local rotationOnly = relative - relative.Position
			object.Size = object.Size * scale
			object.CFrame = pivot * CFrame.new(relative.Position * scale) * rotationOnly
		elseif object:IsA("SpecialMesh") then
			object.Scale = object.Scale * scale
			object.Offset = object.Offset * scale
		elseif object:IsA("Attachment") then
			object.Position = object.Position * scale
		end
	end
end

local function clearAccessoryJoints(accessory)
	for _, object in ipairs(accessory:GetDescendants()) do
		if object:IsA("Weld") or object:IsA("WeldConstraint") or object:IsA("Motor6D") then
			object:Destroy()
		end
	end
end

local function moveAccessoryParts(accessory, delta)
	for _, object in ipairs(accessory:GetDescendants()) do
		if object:IsA("BasePart") then
			object.CFrame = delta * object.CFrame
		end
	end
end

local function weldAccessoryPartsToTarget(accessory, targetPart)
	for _, object in ipairs(accessory:GetDescendants()) do
		if object:IsA("BasePart") then
			object.Anchored = false
			object.CanCollide = false
			object.Massless = true

			local weld = Instance.new("WeldConstraint")
			weld.Name = "R6VisualAccessoryWeld"
			weld.Part0 = targetPart
			weld.Part1 = object
			weld.Parent = object
		end
	end
end

local function fitLayeredVisualToR6(accessory, targetPart)
	local boxCFrame, size = accessory:GetBoundingBox()

	if size.X <= 0 or size.Y <= 0 or size.Z <= 0 then
		return
	end

	local targetWidth = targetPart.Size.X * 2.35
	local targetHeight = targetPart.Size.Y * 1.55
	local targetDepth = math.max(targetPart.Size.Z * 2.15, 1.55)
	local scale = math.min(targetWidth / size.X, targetHeight / size.Y, targetDepth / size.Z)
	scale = math.clamp(scale, 0.18, 0.85)

	scaleAccessoryAroundPivot(accessory, boxCFrame, scale)

	boxCFrame = accessory:GetBoundingBox()

	local desiredBoxCFrame = targetPart.CFrame * CFrame.new(0, -targetPart.Size.Y * 0.03, 0)
	moveAccessoryParts(accessory, desiredBoxCFrame * boxCFrame:Inverse())
end

local function attachLayeredAccessoryAsVisual(accessory, character)
	local targetPart = character:FindFirstChild("Torso")
		or character:FindFirstChild("UpperTorso")
		or character:FindFirstChild("HumanoidRootPart")

	if not targetPart or not targetPart:IsA("BasePart") then
		return false
	end

	local visualPart = getLargestAccessoryPart(accessory)

	if not visualPart then
		return false
	end

	accessory.Parent = character
	clearAccessoryJoints(accessory)
	cleanAccessoryPhysics(accessory)
	fitLayeredVisualToR6(accessory, targetPart)
	weldAccessoryPartsToTarget(accessory, targetPart)

	return true
end

local function getFirstAttachment(parent)
	for _, object in ipairs(parent:GetDescendants()) do
		if object:IsA("Attachment") then
			return object
		end
	end

	return nil
end

local function findCharacterAttachment(character, attachmentName, bodyOnly)
	for _, object in ipairs(character:GetDescendants()) do
		if object:IsA("Attachment") and object.Name == attachmentName and object.Parent and object.Parent:IsA("BasePart")
			and (not bodyOnly or object.Parent.Parent == character) then
			return object
		end
	end

	return nil
end

-- R15 may use either joint layout. Keep the legacy path for rigs without the upgrade.
local function rigidAccessoryAnchor(handle, character)
	if getCharacterRigType(character) ~= Enum.HumanoidRigType.R15 then
		return nil
	end

	local joint = handle:FindFirstChild("AccessoryRigidConstraint")
	if not joint or not joint:IsA("RigidConstraint") then
		return nil
	end

	local first, second = joint.Attachment0, joint.Attachment1
	if not first or not second then
		return nil
	end

	local other = first.Parent == handle and second.Parent or (second.Parent == handle and first.Parent)
	if other and other:IsA("BasePart") and other.Parent == character then
		return other
	end

	return nil
end

local function removeAccessoryJoints(handle, character)
	local oldWeld = handle:FindFirstChild("AccessoryWeld")
	if oldWeld then
		oldWeld:Destroy()
	end

	if getCharacterRigType(character) == Enum.HumanoidRigType.R15 then
		local joint = handle:FindFirstChild("AccessoryRigidConstraint")
		if joint and joint:IsA("RigidConstraint") then
			joint:Destroy()
		end
	end
end

local function weldAccessoryWithAttachments(accessory, character)
	local handle = getAccessoryHandle(accessory)

	if not handle then
		return false
	end

	local accessoryAttachment = getFirstAttachment(handle)

	if not accessoryAttachment then
		return false
	end

	local characterAttachment = findCharacterAttachment(character, accessoryAttachment.Name, getCharacterRigType(character) == Enum.HumanoidRigType.R15)

	if not characterAttachment then
		return false
	end

	cleanAccessoryPhysics(accessory)
	accessory.Parent = character

	removeAccessoryJoints(handle, character)

	handle.CFrame = characterAttachment.WorldCFrame * accessoryAttachment.CFrame:Inverse()

	local weld = Instance.new("Weld")
	weld.Name = "AccessoryWeld"
	weld.Part0 = characterAttachment.Parent
	weld.Part1 = handle
	weld.C0 = characterAttachment.CFrame
	weld.C1 = accessoryAttachment.CFrame
	weld.Parent = handle

	return true
end

local function weldLegacyAccessory(accessory, character)
	local handle = getAccessoryHandle(accessory)
	local head = character:FindFirstChild("Head")

	if not handle or not head or not head:IsA("BasePart") then
		return false
	end

	cleanAccessoryPhysics(accessory)
	accessory.Parent = character

	removeAccessoryJoints(handle, character)

	local attachmentPoint = CFrame.new()

	pcall(function()
		attachmentPoint = accessory.AttachmentPoint
	end)

	local headOffset = CFrame.new(0, head.Size.Y * 0.5, 0)
	handle.CFrame = head.CFrame * headOffset * attachmentPoint:Inverse()

	local weld = Instance.new("Weld")
	weld.Name = "AccessoryWeld"
	weld.Part0 = head
	weld.Part1 = handle
	weld.C0 = headOffset
	weld.C1 = attachmentPoint
	weld.Parent = handle

	return true
end

local function attachAccessoryToCharacter(accessory, character)
	local humanoid = character:FindFirstChildOfClass("Humanoid")

	if isLayeredAccessory(accessory) then
		if getCharacterRigType(character) == Enum.HumanoidRigType.R6 then
			return attachLayeredAccessoryAsVisual(accessory, character)
		end

		if attachLayeredAccessoryToCharacter(accessory, character) then
			return true
		end

		return weldAccessoryWithAttachments(accessory, character)
	end

	local upgraded = getCharacterRigType(character) == Enum.HumanoidRigType.R15
		and character:FindFirstChildWhichIsA("AnimationConstraint", true) ~= nil
	if not upgraded and weldAccessoryWithAttachments(accessory, character) then
		return true
	end

	if humanoid then
		local ok = pcall(function()
			humanoid:AddAccessory(accessory)
		end)

		if ok then
			local handle = getAccessoryHandle(accessory)

			if not handle or handle:FindFirstChild("AccessoryWeld") or rigidAccessoryAnchor(handle, character) then
				cleanAccessoryPhysics(accessory)
				return true
			end
		end
	end

	if upgraded and weldAccessoryWithAttachments(accessory, character) then
		return true
	end

	return weldLegacyAccessory(accessory, character)
end

local function getAccessoryTypeName(accessory)
	local ok, accessoryType = pcall(function()
		return accessory.AccessoryType
	end)

	-- A loaded asset's accessory can read Unknown: it says no type, so it matches any.
	if ok and accessoryType and accessoryType.Name ~= "Unknown" then
		return accessoryType.Name
	end

	return ""
end

local function getSourceAssetId(object)
	local okSource, sourceAssetId = pcall(function()
		return object.SourceAssetId
	end)

	if okSource and tonumber(sourceAssetId) and tonumber(sourceAssetId) > 0 then
		return tonumber(sourceAssetId)
	end

	local okAttribute, attributeAssetId = pcall(function()
		return object:GetAttribute("AssetId")
	end)

	if okAttribute and tonumber(attributeAssetId) then
		return tonumber(attributeAssetId)
	end

	return nil
end

-- The mesh a piece shows, or "" when it has none to compare.
local function handleMeshId(accessory)
	local handle = accessory:FindFirstChild("Handle")

	if handle and handle:IsA("MeshPart") then
		return handle.MeshId
	end

	local mesh = handle and handle:FindFirstChildOfClass("SpecialMesh")
	return mesh and mesh.MeshId or ""
end

local function accessoryMatches(accessory, candidate, assetId)
	local targetTypeName = getAccessoryTypeName(accessory)
	local candidateTypeName = getAccessoryTypeName(candidate)
	local targetAssetId = tonumber(assetId) or getSourceAssetId(accessory)
	local candidateAssetId = getSourceAssetId(candidate)

	if targetAssetId and candidateAssetId and candidateAssetId == targetAssetId then
		return true
	end

	if candidate.Name == accessory.Name then
		-- One creator can give a torso and its arms the same accessory name.
		if handleMeshId(candidate) ~= "" and handleMeshId(accessory) ~= "" and handleMeshId(candidate) ~= handleMeshId(accessory) then
			return false
		end

		return candidateTypeName == targetTypeName or candidateTypeName == "" or targetTypeName == ""
	end

	return false
end

local function characterHasMatchingAccessory(character, accessory, assetId)
	for _, child in ipairs(character:GetChildren()) do
		if child:IsA("Accessory") and accessoryMatches(accessory, child, assetId) then
			return true
		end
	end

	return false
end

local function removeMatchingAccessory(character, accessory, assetId)
	for _, child in ipairs(character:GetChildren()) do
		if child:IsA("Accessory") and accessoryMatches(accessory, child, assetId) then
			child:Destroy()
		end
	end
end

local function applyAssetToCharacter(assetModel, character, assetId)
	local applied = false

	for _, object in ipairs(assetModel:GetDescendants()) do
		if object:IsA("Accessory") then
			local clone = object:Clone()
			local cloneIsLayered = isLayeredAccessory(clone)

			-- The description's copy of a layered item stays where it loaded in edit
			-- mode; the clone attached below is placed, so it replaces that copy.
			if cloneIsLayered then
				removeMatchingAccessory(character, clone, assetId)
			end

			if not cloneIsLayered and characterHasMatchingAccessory(character, clone, assetId) then
				clone:Destroy()
				applied = true
			elseif attachAccessoryToCharacter(clone, character) then
				applied = true
			else
				clone:Destroy()
			end
		elseif object:IsA("Shirt") then
			destroyChildrenOfClass(character, "Shirt")
			object:Clone().Parent = character
			applied = true
		elseif object:IsA("Pants") then
			destroyChildrenOfClass(character, "Pants")
			object:Clone().Parent = character
			applied = true
		elseif object:IsA("ShirtGraphic") then
			destroyChildrenOfClass(character, "ShirtGraphic")
			object:Clone().Parent = character
			applied = true
		elseif object:IsA("BodyColors") then
			destroyChildrenOfClass(character, "BodyColors")
			object:Clone().Parent = character
			applied = true
		elseif object:IsA("CharacterMesh") then
			object:Clone().Parent = character
			applied = true
		elseif object:IsA("Decal") and object.Name == "face" then
			local head = character:FindFirstChild("Head")

			if head then
				local oldFace = head:FindFirstChild("face")

				if oldFace then
					oldFace:Destroy()
				end

				object:Clone().Parent = head
				applied = true
			end
		end
	end

	return applied
end

local bodyPartNames = {
	Head = true, Torso = true, ["Left Arm"] = true, ["Right Arm"] = true, ["Left Leg"] = true, ["Right Leg"] = true,
	UpperTorso = true, LowerTorso = true, LeftUpperArm = true, LeftLowerArm = true, LeftHand = true,
	RightUpperArm = true, RightLowerArm = true, RightHand = true, LeftUpperLeg = true, LeftLowerLeg = true, LeftFoot = true,
	RightUpperLeg = true, RightLowerLeg = true, RightFoot = true
}

-- `gradientData` is optional and wins over the flat colour when present: each
-- body part is painted with the gradient sampled at its own height. Anything
-- the gradient has no height for falls back to the flat colour, so a rig with
-- non-standard parts still comes out fully coloured.
local function applyBodyColor(character, bodyColorData, gradientData)
	local bodyColors = character:FindFirstChildOfClass("BodyColors")

	if not bodyColors then
		bodyColors = Instance.new("BodyColors")
		bodyColors.Parent = character
	end

	local color = BodyColor.toColor3(bodyColorData)
	local gradient = Gradient.normalize(gradientData)
	local slots = gradient and Gradient.slotColors(gradient) or nil

	bodyColors.HeadColor3 = slots and slots.Head or color
	bodyColors.LeftArmColor3 = slots and slots.LeftArm or color
	bodyColors.RightArmColor3 = slots and slots.RightArm or color
	bodyColors.LeftLegColor3 = slots and slots.LeftLeg or color
	bodyColors.RightLegColor3 = slots and slots.RightLeg or color
	bodyColors.TorsoColor3 = slots and slots.Torso or color

	for _, object in ipairs(character:GetDescendants()) do
		if object:IsA("BasePart") and bodyPartNames[object.Name] and not object:FindFirstAncestorOfClass("Accessory") then
			object.Color = (gradient and Gradient.partColor(gradient, object.Name)) or color
		end
	end
end

-- A Decal keeps rendering on a fully transparent part, so the face has to be
-- hidden alongside the head itself.
local function applyHeadTransparency(character, transparent)
	local head = character:FindFirstChild("Head")

	if not head or not head:IsA("BasePart") then
		return
	end

	local value = transparent and 1 or 0
	head.Transparency = value

	for _, child in ipairs(head:GetChildren()) do
		if child:IsA("Decal") or child:IsA("Texture") then
			child.Transparency = value
		end
	end
end

local function findBodyAttachment(character, attachmentName, excludeRoot)
	for _, object in ipairs(character:GetDescendants()) do
		if object:IsA("Attachment")
			and object.Name == attachmentName
			and object.Parent
			and object.Parent:IsA("BasePart")
			and not object:IsDescendantOf(excludeRoot)
		then
			return object
		end
	end

	return nil
end

local function getAccessoryAnchorPart(handle, character)
	local rigidAnchor = rigidAccessoryAnchor(handle, character)
	if rigidAnchor then
		return rigidAnchor
	end

	-- Whatever Roblox already welded the handle to is the ground truth.
	for _, object in ipairs(handle:GetChildren()) do
		if object:IsA("Weld") or object:IsA("Motor6D") then
			local other = object.Part0 ~= handle and object.Part0 or object.Part1

			if other and other ~= handle and other:IsDescendantOf(character) then
				return other
			end
		end
	end

	-- Otherwise match the attachment name (HatAttachment, HairAttachment, ...).
	local accessoryAttachment = getFirstAttachment(handle)

	if accessoryAttachment then
		local bodyAttachment = findBodyAttachment(character, accessoryAttachment.Name, handle)

		if bodyAttachment then
			return bodyAttachment.Parent
		end
	end

	return character:FindFirstChild("Head")
		or character:FindFirstChild("UpperTorso")
		or character:FindFirstChild("Torso")
end

-- Lifts an Accessory's parts out of the Accessory shell and welds them straight
-- to the body part they were attached to, so the spawned rig is plain welded
-- geometry with no Accessory instances left to fight with.
local function unwrapAccessory(accessory, character)
	local handle = getAccessoryHandle(accessory)

	if not handle then
		accessory:Destroy()
		return false
	end

	local anchorPart = getAccessoryAnchorPart(handle, character)

	if not anchorPart then
		return false
	end

	if getCharacterRigType(character) == Enum.HumanoidRigType.R15 then
		removeAccessoryJoints(handle, character)
	end
	local parts = {}

	for _, object in ipairs(accessory:GetDescendants()) do
		if object:IsA("BasePart") then
			table.insert(parts, object)
		end
	end

	for _, part in ipairs(parts) do
		local worldCFrame = part.CFrame

		for _, joint in ipairs(part:GetChildren()) do
			if joint:IsA("Weld") or joint:IsA("WeldConstraint") or joint:IsA("Motor6D") then
				joint:Destroy()
			end
		end

		if part == handle then
			part.Name = accessory.Name
		else
			part.Name = accessory.Name .. "_" .. part.Name
		end

		part.Parent = character
		part.CFrame = worldCFrame
		part.Anchored = anchorPart.Anchored
		part.CanCollide = false
		part.Massless = true

		local weld = Instance.new("Weld")
		weld.Name = "AccessoryHandleWeld"
		weld.Part0 = anchorPart
		weld.Part1 = part
		weld.C0 = anchorPart.CFrame:ToObjectSpace(worldCFrame)
		weld.C1 = CFrame.new()
		weld.Parent = part
	end

	accessory:Destroy()
	return true
end

-- Layered clothing deforms through WrapLayer/WrapTarget and only works while it
-- is still an Accessory, so those are left intact.
local function flattenAccessories(character)
	local flattened = 0
	local skipped = 0

	for _, child in ipairs(character:GetChildren()) do
		if child:IsA("Accessory") then
			if isLayeredAccessory(child) then
				skipped += 1
			elseif unwrapAccessory(child, character) then
				flattened += 1
			end
		end
	end

	return flattened, skipped
end

local function createCharacterFromDescription(description, rigType)
	local okAsync, asyncCharacter = pcall(function()
		return Players:CreateHumanoidModelFromDescriptionAsync(description, rigType)
	end)

	if okAsync and asyncCharacter then
		return asyncCharacter
	end

	local okSync, syncCharacter = pcall(function()
		return Players:CreateHumanoidModelFromDescription(description, rigType)
	end)

	if okSync and syncCharacter then
		return syncCharacter
	end

	return nil
end

local function createBaseCharacter(parent, anchored, rigTypeText, description, name, onCreated)
	local rigType = rigTypeText == "R6" and Enum.HumanoidRigType.R6 or Enum.HumanoidRigType.R15
	local character = nil
	local descriptionApplied = false

	if description then
		character = createCharacterFromDescription(description, rigType)
		descriptionApplied = character ~= nil
	end

	if not character then
		character = createCharacterFromDescription(Instance.new("HumanoidDescription"), rigType)
	end

	if not character then
		return nil, { "Could not create " .. tostring(rigTypeText) .. " rig." }, false
	end

	local trimmed = type(name) == "string" and name:match("^%s*(.-)%s*$") or ""
	character.Name = trimmed ~= "" and trimmed or "Character"
	onCreated(character)
	character.Parent = parent
	setCharacterPrimaryPart(character)

	applyBodyColor(character, BodyColor.DEFAULT_BODY)
	hideCharacterName(character)
	cleanCharacterScripts(character)
	normalizeCharacterPivots(character)
	setCharacterPhysics(character, anchored)
	normalizeCharacterPivots(character)

	return character, {}, descriptionApplied
end

-- options: { parent, anchored, rigType, ids, bodyColor, bodyGradient, transparentHead, name, onCreated }
local function buildCharacter(options)
	local parent = options.parent
	local anchored = options.anchored ~= false
	local rigTypeText = options.rigType == "R6" and "R6" or "R15"
	local idList = options.ids or {}
	local hideHead = options.transparentHead == true

	local selectedBodyColor = BodyColor.copy(options.bodyColor)
	local selectedGradient = Gradient.copy(options.bodyGradient)
	local description, _, expandedIds = createDescriptionFromIds(idList, rigTypeText)
	local character, errors = createBaseCharacter(parent, anchored, rigTypeText, description, options.name, options.onCreated)
	local failed = {}

	if not character then
		return nil, errors
	end

	applyBodyColor(character, selectedBodyColor, selectedGradient)

	if rigTypeText ~= "R6" then
		local humanoid = character:FindFirstChildOfClass("Humanoid")

		if humanoid then
			pcall(function()
				humanoid:ApplyDescription(description)
			end)

			pcall(function()
				humanoid:BuildRigFromAttachments()
			end)
		end
	end

	for _, id in ipairs(expandedIds) do
		local info = Catalog.assetInfo(id)
		local assetName = info and info.Name or ("ID " .. tostring(id))
		local assetTypeId = tonumber(info and info.AssetTypeId)
		local isLayered = assetTypeId and isLayeredAssetTypeId(assetTypeId)
		-- Every item is loaded, even one the description should have put on: the
		-- description can drop a rigid piece with no error, and a piece it did put
		-- on matches by name, so its clone is dropped.
		do
			local assetModel = loadAsset(id)

			if assetModel then
				local ok, applied = pcall(function()
					return applyAssetToCharacter(assetModel, character, id)
				end)

				assetModel:Destroy()

				if not ok or not applied then
					if isLayered and rigTypeText == "R6" then
						table.insert(errors, assetName .. " loaded, but R6 can only show it as a visual accessory.")
					else
						table.insert(errors, assetName .. " loaded, but was not applied.")
						failed[id] = errors[#errors]
					end
				end
			else
				table.insert(errors, "Could not load " .. assetName .. ". ID: " .. tostring(id))
				failed[id] = errors[#errors]
			end
		end
	end

	local humanoid = character:FindFirstChildOfClass("Humanoid")

	if humanoid then
		pcall(function()
			humanoid:BuildRigFromAttachments()
		end)
	end

	applyBodyColor(character, selectedBodyColor, selectedGradient)
	applyHeadTransparency(character, hideHead)
	hideCharacterName(character)
	normalizeCharacterPivots(character)
	setCharacterPhysics(character, anchored)
	normalizeCharacterPivots(character)

	return character, errors, failed, expandedIds
end

local function placeCharacterCentered(character, height, yaw, centerOffset)
	local targetCoreCFrame = CFrame.new(0, height / 2, 0) * CFrame.Angles(0, math.rad(yaw), 0)
	local targetRootCFrame = targetCoreCFrame

	if centerOffset then
		targetRootCFrame = targetCoreCFrame * centerOffset:Inverse()
	end

	moveCharacterByRoot(character, targetRootCFrame)
end

local function getDefaultPreviewYaw(rigTypeText)
	if rigTypeText == "R6" then
		return 0
	end

	return 180
end

local function isInsideAccessory(object)
	local current = object.Parent

	while current do
		if current:IsA("Accessory") then
			return true
		end

		current = current.Parent
	end

	return false
end

local function includePartInBounds(part, minPoint, maxPoint)
	local half = part.Size * 0.5

	for _, x in ipairs({ -half.X, half.X }) do
		for _, y in ipairs({ -half.Y, half.Y }) do
			for _, z in ipairs({ -half.Z, half.Z }) do
				local point = part.CFrame:PointToWorldSpace(Vector3.new(x, y, z))
				minPoint = Vector3.new(math.min(minPoint.X, point.X), math.min(minPoint.Y, point.Y), math.min(minPoint.Z, point.Z))
				maxPoint = Vector3.new(math.max(maxPoint.X, point.X), math.max(maxPoint.Y, point.Y), math.max(maxPoint.Z, point.Z))
			end
		end
	end

	return minPoint, maxPoint
end

local function getCoreCharacterBoundingBox(character)
	local minPoint = nil
	local maxPoint = nil

	for _, object in ipairs(character:GetDescendants()) do
		if object:IsA("BasePart") and not isInsideAccessory(object) then
			if not minPoint then
				minPoint = object.Position
				maxPoint = object.Position
			end

			minPoint, maxPoint = includePartInBounds(object, minPoint, maxPoint)
		end
	end

	if not minPoint or not maxPoint then
		return character:GetBoundingBox()
	end

	return CFrame.new((minPoint + maxPoint) * 0.5), maxPoint - minPoint
end

-- CharacterBuilder ------------------------------------------------------------
--
-- Tessel's entry point. A build always ends anchored, script-free and with its
-- name hidden, as the plugin's builds do, and the model carries its recipe in
-- the AvatarRecipe attribute so Tessel can save, edit or rebuild it later.

local CharacterBuilder = {}

local function hasWord(text, word)
	return string.find(text, "%f[%w]" .. word .. "%f[%W]") ~= nil
end

local function scaleValue(humanoid, name)
	local value = humanoid and humanoid:FindFirstChild(name)

	if value and value:IsA("NumberValue") then
		return value.Value
	end

	return 0
end

local function buildAndDescribe(options, onCreated)
	local rigTypeText = options.rig == "R6" and "R6" or "R15"
	local character, errors, failed, expandedIds = buildCharacter({
		parent = options.parent,
		anchored = true,
		rigType = rigTypeText,
		ids = options.ids,
		bodyColor = options.bodyColor,
		bodyGradient = options.gradient,
		transparentHead = options.head == "transparent",
		name = options.name,
		onCreated = onCreated
	})

	if not character then
		return { items = {}, warnings = {}, errors = errors or {}, recipe = "" }
	end

	local items = {}
	local recipeItems = {}
	local warnings = {}

	for _, id in ipairs(expandedIds) do
		local info = Catalog.assetInfo(id)
		local name = info and info.Name or ("ID " .. tostring(id))
		local creator = info and type(info.Creator) == "table" and info.Creator.Name or ""
		local itemType = Catalog.categoryOf(info)

		table.insert(items, {
			id = id,
			type = itemType,
			name = name,
			creator = creator,
			applied = failed[id] == nil,
			reason = failed[id]
		})
		table.insert(recipeItems, { id = id, type = itemType, name = name, creator = creator })

		if rigTypeText == "R15" and hasWord(name, "R6") then
			table.insert(warnings, name .. " is made for R6 and breaks at the elbow on R15")
		end
	end

	if rigTypeText == "R15" then
		local humanoid = character:FindFirstChildOfClass("Humanoid")

		if scaleValue(humanoid, "BodyTypeScale") ~= 0 or scaleValue(humanoid, "BodyProportionScale") ~= 0 then
			table.insert(warnings, "the body is not at classic scale")
		end
	end

	local recipe = HttpService:JSONEncode({
		version = 1,
		name = character.Name,
		rig = rigTypeText,
		ids = Util.validIds(options.ids),
		bodyColor = BodyColor.copy(options.bodyColor),
		gradient = Gradient.copy(options.gradient),
		head = options.head == "transparent" and "transparent" or "normal",
		items = recipeItems
	})

	character:SetAttribute("AvatarRecipe", recipe)

	return { model = character, items = items, warnings = warnings, errors = errors, recipe = recipe }
end

-- options: { parent, rig, ids, bodyColor, gradient, head, name }
function CharacterBuilder.build(options)
	-- The character stands in the place before its items load. The undo step is
	-- Studio's own and cannot be cancelled, so a build that fails takes it out.
	local character = nil
	local built, result = pcall(buildAndDescribe, options, function(created)
		character = created
	end)

	if not built then
		if character then
			character:Destroy()
		end

		error(result, 0)
	end

	return result
end

return CharacterBuilder
