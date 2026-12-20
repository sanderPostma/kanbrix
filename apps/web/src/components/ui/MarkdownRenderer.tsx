import type React from 'react';
import { addTaskCheckboxes, sanitizeRichText } from "../../lib/richText";

type MarkdownRendererProps = {
    content: string;
    className?: string;
};

export const MarkdownRenderer: React.FC<MarkdownRendererProps> = ({
    content,
    className = '',
}) => {
    const sanitizedContent = addTaskCheckboxes(sanitizeRichText(content));

    return (
        <div
            className={`prose prose-sm max-w-none dark:prose-invert ${className}`}
            // biome-ignore lint/security/noDangerouslySetInnerHtml: sanitized via DOMPurify in sanitizeRichText
            dangerouslySetInnerHTML={{ __html: sanitizedContent }}
        />
    );
};

export default MarkdownRenderer;
