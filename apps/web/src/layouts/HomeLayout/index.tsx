import { Outlet, useLocation } from "react-router-dom";
import { useGateway } from "@/providers/GatewayProvider/context";
import { HomeNavbar } from "@/components/Navbar/HomeNavbar";

export function HomeLayout() {
  const { agentsFetched } = useGateway();
  // The new-agent page waits for the snapshot, which sends a guest home instead.
  const held = useLocation().pathname === "/new" && !agentsFetched;

  return (
    <>
      <HomeNavbar />
      {!held && <Outlet />}
    </>
  );
}
