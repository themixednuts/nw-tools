for l3 = 1, 3 do
	local l4 = l3 * 2
	t[l3] = function()
		l4 = l4 + 1
		return l4
	end
	if l4 > 4 then
		break
	end
end
local l0 = t
return function()
	return l0
end
