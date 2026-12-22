import type { VercelRequest, VercelResponse } from "@vercel/node";
import { getBaseUrl, setCorsHeaders } from "../../lib/store";

export default function handler(
  req: VercelRequest,
  res: VercelResponse
): void {
  setCorsHeaders(res);

  if (req.method === "OPTIONS") {
    res.status(204).end();
    return;
  }

  if (req.method !== "GET") {
    res.status(405).json({ ok: false, error: "Method not allowed. Use GET." });
    return;
  }

  const baseUrl = getBaseUrl(req);

  const schema = {
    openapi: "3.1.0",
    info: {
      title: "Rustudio Companion",
      version: "1.0.0",
      description:
        "Bridge between ChatGPT Custom GPT Actions and a live Rustudio Android MCP server using a user's Connect Code.",
    },
    servers: [
      {
        url: baseUrl,
        description: "Rustudio MCP Relay",
      },
    ],
    paths: {
      "/api/gpt/tools": {
        post: {
          operationId: "listTools",
          summary: "List available Rustudio MCP tools",
          description:
            "Retrieves all tools currently exposed by the user's Rustudio Android instance. Always call this before invoking an unfamiliar tool.",
          requestBody: {
            required: true,
            content: {
              "application/json": {
                schema: {
                  $ref: "#/components/schemas/ListToolsRequest",
                },
              },
            },
          },
          responses: {
            "200": {
              description: "List of available MCP tools",
              content: {
                "application/json": {
                  schema: {
                    $ref: "#/components/schemas/ListToolsResponse",
                  },
                },
              },
            },
            "503": {
              description: "Rustudio is offline or unreachable",
              content: {
                "application/json": {
                  schema: {
                    $ref: "#/components/schemas/ErrorResponse",
                  },
                },
              },
            },
          },
        },
      },
      "/api/gpt/call": {
        post: {
          operationId: "callTool",
          summary: "Call a Rustudio MCP tool",
          description:
            "Executes a named MCP tool on the user's live Rustudio Android instance with JSON arguments. Also accepts action='list_tools'.",
          requestBody: {
            required: true,
            content: {
              "application/json": {
                schema: {
                  $ref: "#/components/schemas/CallToolRequest",
                },
              },
            },
          },
          responses: {
            "200": {
              description: "Tool execution result",
              content: {
                "application/json": {
                  schema: {
                    $ref: "#/components/schemas/CallToolResponse",
                  },
                },
              },
            },
            "503": {
              description: "Rustudio is offline or unreachable",
              content: {
                "application/json": {
                  schema: {
                    $ref: "#/components/schemas/ErrorResponse",
                  },
                },
              },
            },
          },
        },
      },
    },
    components: {
      schemas: {
        ListToolsRequest: {
          type: "object",
          required: ["connectCode", "action"],
          properties: {
            connectCode: {
              type: "string",
              description:
                "The user's 32-128 character Rustudio Connect Code from Rustudio MCP Settings.",
            },
            action: {
              type: "string",
              enum: ["list_tools"],
              default: "list_tools",
              description: "Must be 'list_tools' to list available MCP tools.",
            },
          },
        },
        CallToolRequest: {
          type: "object",
          required: ["connectCode", "action", "toolName"],
          properties: {
            connectCode: {
              type: "string",
              description:
                "The user's 32-128 character Rustudio Connect Code from Rustudio MCP Settings.",
            },
            action: {
              type: "string",
              enum: ["call_tool"],
              default: "call_tool",
              description: "Must be 'call_tool' to invoke a tool.",
            },
            toolName: {
              type: "string",
              description: "Exact name of the MCP tool returned by listTools.",
            },
            arguments: {
              type: "object",
              description: "JSON arguments object matching the tool's inputSchema.",
              additionalProperties: true,
            },
          },
        },
        ListToolsResponse: {
          type: "object",
          properties: {
            ok: { type: "boolean" },
            tools: {
              type: "array",
              items: {
                type: "object",
                additionalProperties: true,
              },
            },
          },
        },
        CallToolResponse: {
          type: "object",
          properties: {
            ok: { type: "boolean" },
            toolName: { type: "string" },
            isError: { type: "boolean" },
            content: {
              type: "array",
              items: {
                type: "object",
                additionalProperties: true,
              },
            },
            structuredContent: {
              type: "object",
              additionalProperties: true,
            },
          },
        },
        ErrorResponse: {
          type: "object",
          properties: {
            ok: { type: "boolean" },
            error: { type: "string" },
          },
        },
      },
    },
  };

  res.setHeader("Content-Type", "application/json; charset=utf-8");
  res.setHeader("Cache-Control", "public, max-age=60");
  res.status(200).json(schema);
}
