local function l0(a0, a1)
	if a0 then
		g(a0)
		return
	end
	local l2 = a1 + 1
	h(l2)
end
local function l1(a0, a1)
	if a0 then
		return
	else
		local l2 = a0
		h(l2)
	end
	h(a1)
end
l0(l1)
