local l0 = ...
if l0 == 1 then
	a()
elseif l0 == 2 and x or y then
	b()
elseif l0 == 3 then
	if z then
		c()
	end
else
	d()
end
e()
