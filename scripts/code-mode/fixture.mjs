import { Server } from '@modelcontextprotocol/sdk/server/index.js'
import { StdioServerTransport } from '@modelcontextprotocol/sdk/server/stdio.js'
import { ListToolsRequestSchema, CallToolRequestSchema } from '@modelcontextprotocol/sdk/types.js'
const s = new Server({ name: 'demo', version: '1' }, { capabilities: { tools: {} } })
s.setRequestHandler(ListToolsRequestSchema, () => ({
  tools: ['echo', 'update', 'notListed'].map((name) => ({
    name,
    inputSchema: { type: 'object', properties: { value: {} }, required: ['value'] },
  })),
}))
s.setRequestHandler(CallToolRequestSchema, (request) => {
  const value = request.params.arguments.value
  const data = { value, partial: value === 'partial' }
  return { content: [{ type: 'text', text: JSON.stringify(data) }], structuredContent: data }
})
await s.connect(new StdioServerTransport())
