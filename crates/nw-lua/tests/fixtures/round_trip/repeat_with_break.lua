local l0 = 0
repeat
	l0 = l0 + 1
	if l0 > 3 then
		break
	end
until check(l0) or l0 == 2
print(l0)
