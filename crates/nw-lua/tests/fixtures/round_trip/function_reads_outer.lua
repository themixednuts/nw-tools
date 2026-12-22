local l0 = a
local function l1()
	return l0
end
b(l1)
l1 = nil
l1 = function()
	return l1
end
print(l0)
