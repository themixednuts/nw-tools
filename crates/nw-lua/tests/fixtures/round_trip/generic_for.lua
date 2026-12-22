for l3, l4 in next, t do
	if not l4 then
		for l8 = #l4, 1, -1 do
			if l4[l8] == l3 then
				break
			end
		end
	elseif l3 then
		return l4
	end
end
