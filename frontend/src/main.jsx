import React from "react";
import { createRoot } from "react-dom/client";
import Public from "./Public.jsx";
import Admin from "./Admin.jsx";
import "./styles.css";

const isAdmin = window.location.pathname.startsWith("/adm/login");
createRoot(document.getElementById("root")).render(
  <React.StrictMode>{isAdmin ? <Admin /> : <Public />}</React.StrictMode>
);
