local l0 = {}
l0.goto = function(a0, a1)
	a0.goto = a1
	return a1
end
l0:goto(1)
goto = l0.goto
