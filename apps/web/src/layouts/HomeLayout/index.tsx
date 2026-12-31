import { Outlet, useLocation } from "react-router-dom";
import { useGateway } from "@/providers/GatewayProvider/context";
import { HomeNavbar } from "@/components/Navbar/HomeNavbar";

export function HomeLayout() {
  const { isOperator } = useGateway();
  // The new-agent page is for an operator, so it waits until the user is known to be one.
  const held = useLocation().pathname === "/new" && !isOperator;

  return (
    <>
      <HomeNavbar />
      {!held && <Outlet />}
    </>
  );
}
